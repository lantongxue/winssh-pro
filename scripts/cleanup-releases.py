#!/usr/bin/env python3
"""按「满 20 删前 19」的滚动策略清理过时的 GitHub Releases 与 git tags。

项目采用满 20 进 1 的版本号策略（例如 v0.0.20 之后是 v0.1.0）。每次正式发版
成功后由 `.github/workflows/release.yml` 的 `cleanup` job 调用：

1. 拉取仓库全部分页的 git tags 与非 draft 的 GitHub Releases，提取所有形如
   `v<major>.<minor>.<patch>` 的正式版本号并按数值升序排列。
2. 若传入 `--current-tag`：
   - 当已发布的正式版中存在比 `current-tag` 更新的版本时（例如手动
     workflow_dispatch 给旧版本补传平台产物），直接跳过清理，避免误删。
   - 仅统计 `<= current-tag` 的版本，避免仓库里提前打好的未发布 tag 把当前
     刚发布的版本顶进清理范围。
3. 只要待评估的正式版本总数 >= 20，就按轮次清理最旧的 19 个版本（如历史积压
   超过一轮则循环滚到不足 20 个为止），永远至少保留最新的 1 个版本，确保下次
   发版时 `git-cliff` 仍能找到上一个 tag 生成变更日志。
4. 对每个待清理的版本，先删除对应的 GitHub Release（若有），再删除远端 git
   tag（若有），避免先删 tag 留下悬空 release。

本地预览示例（只打印清理计划，不执行删除）：
  GITHUB_TOKEN=... GITHUB_REPOSITORY=lantongxue/winssh-pro \\
    python3 scripts/cleanup-releases.py --dry-run
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from typing import AbstractSet, Any, Sequence

VERSION_TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
NEXT_LINK_RE = re.compile(r'<([^>]+)>\s*;\s*rel="next"')

DEFAULT_THRESHOLD = 20
DEFAULT_PRUNE_BATCH = 19
DEFAULT_API_URL = "https://api.github.com"
REQUEST_TIMEOUT_SECS = 30
MAX_RETRIES = 3

VersionTuple = tuple[int, int, int]


def parse_version_tag(tag: str) -> VersionTuple | None:
    """解析 `v<major>.<minor>.<patch>` 为数值三元组，非正式版 tag 返回 None。"""
    match = VERSION_TAG_RE.match(tag)
    if not match:
        return None
    return (int(match.group(1)), int(match.group(2)), int(match.group(3)))


def sort_version_tags(tags: Sequence[str]) -> list[str]:
    """筛出合法正式版 tag，去重并按版本号升序排列（最旧在前、最新在后）。"""
    unique_valid: dict[str, VersionTuple] = {}
    for tag in tags:
        parsed = parse_version_tag(tag)
        if parsed is not None:
            unique_valid[tag] = parsed
    return sorted(unique_valid.keys(), key=lambda t: (unique_valid[t], t))


def select_versions_to_prune(
    sorted_versions: Sequence[str],
    threshold: int = DEFAULT_THRESHOLD,
    prune_batch: int = DEFAULT_PRUNE_BATCH,
    protected_tags: AbstractSet[str] = frozenset(),
) -> tuple[list[str], list[str]]:
    """按滚动批次计算需要清理与保留的版本列表。

    规则：总数达到 `threshold`（默认 20）时，每轮清理最旧的 `prune_batch`
    （默认 19）个，直到剩余不足 `threshold`。因为 `prune_batch < threshold`，
    最新至少 `threshold - prune_batch`（默认 1）个版本永远会被保留。
    """
    if threshold < 2:
        raise ValueError(f"threshold must be >= 2, got {threshold}")
    if prune_batch < 1 or prune_batch >= threshold:
        raise ValueError(
            f"prune_batch must be in [1, threshold - 1], got {prune_batch} (threshold={threshold})"
        )

    prune_count = 0
    remaining = len(sorted_versions)
    while remaining >= threshold:
        prune_count += prune_batch
        remaining -= prune_batch

    raw_prune = sorted_versions[:prune_count]
    kept = list(sorted_versions[prune_count:])

    to_prune: list[str] = []
    for tag in raw_prune:
        if tag in protected_tags:
            kept.append(tag)
        else:
            to_prune.append(tag)

    if protected_tags:
        kept = sort_version_tags(kept)

    return to_prune, kept


def parse_next_link(link_header: str | None, expected_origin: tuple[str, str] | None = None) -> str | None:
    """从 GitHub 响应的 `Link` 头里提取 `rel="next"` 下一页 URL。"""
    if not link_header:
        return None
    for part in link_header.split(","):
        match = NEXT_LINK_RE.search(part)
        if match:
            url = match.group(1)
            if expected_origin is not None:
                parsed = urllib.parse.urlparse(url)
                if (parsed.scheme, parsed.netloc) != expected_origin:
                    raise RuntimeError(
                        f"Refusing to follow pagination link to unexpected origin: {url}"
                    )
            return url
    return None


@dataclass
class CleanupPlan:
    total_considered: int
    to_prune: list[str]
    kept: list[str]
    skipped_reason: str | None = None


def build_cleanup_plan(
    remote_tags: AbstractSet[str],
    published_releases_by_tag: dict[str, list[int]],
    current_tag: str | None = None,
    threshold: int = DEFAULT_THRESHOLD,
    prune_batch: int = DEFAULT_PRUNE_BATCH,
) -> CleanupPlan:
    """结合远端 tag 与已发布 release 计算本次清理计划（纯函数，便于单测）。"""
    published_formal_tags = sort_version_tags(list(published_releases_by_tag.keys()))

    protected: set[str] = set()
    cutoff: VersionTuple | None = None

    if current_tag:
        current_version = parse_version_tag(current_tag)
        if current_version is None:
            return CleanupPlan(
                total_considered=0,
                to_prune=[],
                kept=[],
                skipped_reason=f"Current tag '{current_tag}' is not a formal vX.Y.Z release tag.",
            )

        if published_formal_tags:
            latest_published = published_formal_tags[-1]
            latest_published_version = parse_version_tag(latest_published)
            assert latest_published_version is not None
            if current_version < latest_published_version:
                return CleanupPlan(
                    total_considered=0,
                    to_prune=[],
                    kept=[],
                    skipped_reason=(
                        f"Current tag '{current_tag}' is older than latest published release "
                        f"'{latest_published}'; skipping cleanup for backfill run."
                    ),
                )

        protected.add(current_tag)
        cutoff = current_version

    # 取远端 tag 与已发布 release 的并集：哪怕此前有人手动删过 release 留下孤儿 tag，
    # 或者删过 tag 留下孤儿 release，这一轮都会一并收干净。
    combined = set(remote_tags) | set(published_releases_by_tag.keys())
    if current_tag:
        combined.add(current_tag)

    sorted_all = sort_version_tags(list(combined))
    if cutoff is not None:
        considered = [
            tag for tag in sorted_all
            if (ver := parse_version_tag(tag)) is not None and ver <= cutoff
        ]
    else:
        considered = sorted_all

    to_prune, kept = select_versions_to_prune(
        considered,
        threshold=threshold,
        prune_batch=prune_batch,
        protected_tags=protected,
    )
    return CleanupPlan(
        total_considered=len(considered),
        to_prune=to_prune,
        kept=kept,
    )


class GitHubApiError(RuntimeError):
    def __init__(self, status: int, url: str, body: str) -> None:
        self.status = status
        self.url = url
        self.body = body
        super().__init__(f"GitHub API HTTP {status} for {url}: {body}")


class GitHubClient:
    """最小化的 GitHub REST API 客户端（纯标准库，无额外依赖）。"""

    def __init__(
        self,
        repo: str,
        token: str,
        api_base: str = DEFAULT_API_URL,
        sleep_fn=time.sleep,
    ) -> None:
        self.repo = repo
        self.token = token
        self.api_base = api_base.rstrip("/")
        parsed = urllib.parse.urlparse(self.api_base)
        self._origin = (parsed.scheme, parsed.netloc)
        self._sleep = sleep_fn

    def _headers(self) -> dict[str, str]:
        return {
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {self.token}",
            "X-GitHub-Api-Version": "2022-11-28",
            "User-Agent": "winssh-pro-release-cleanup",
        }

    def _request(self, method: str, url: str) -> tuple[int, Any, str | None]:
        """发送 HTTP 请求并对 429 / 5xx / 网络抖动做有限次重试。"""
        for attempt in range(1, MAX_RETRIES + 1):
            req = urllib.request.Request(url, headers=self._headers(), method=method)
            try:
                with urllib.request.urlopen(req, timeout=REQUEST_TIMEOUT_SECS) as resp:
                    status = resp.status
                    link = resp.headers.get("Link")
                    raw = resp.read()
                    data = json.loads(raw.decode("utf-8")) if raw else None
                    return status, data, link
            except urllib.error.HTTPError as exc:
                try:
                    body = exc.read().decode("utf-8", errors="replace").strip()
                    retry_after_hdr = exc.headers.get("Retry-After") if exc.headers else None
                    rate_remaining = (
                        exc.headers.get("X-RateLimit-Remaining") if exc.headers else None
                    )
                finally:
                    exc.close()
                is_rate_limited = exc.code == 429 or (
                    exc.code == 403 and (retry_after_hdr is not None or rate_remaining == "0")
                )
                is_transient = exc.code >= 500 or is_rate_limited
                if is_transient and attempt < MAX_RETRIES:
                    delay = self._retry_delay(attempt, retry_after_hdr)
                    print(
                        f"Retrying {method} {url} after HTTP {exc.code} in {delay}s "
                        f"(attempt {attempt}/{MAX_RETRIES})...",
                        file=sys.stderr,
                    )
                    self._sleep(delay)
                    continue
                raise GitHubApiError(exc.code, url, body) from exc
            except (urllib.error.URLError, TimeoutError) as exc:
                if attempt < MAX_RETRIES:
                    delay = self._retry_delay(attempt, None)
                    print(
                        f"Retrying {method} {url} after network error ({exc}) in {delay}s "
                        f"(attempt {attempt}/{MAX_RETRIES})...",
                        file=sys.stderr,
                    )
                    self._sleep(delay)
                    continue
                raise RuntimeError(f"Network error for {method} {url}: {exc}") from exc

        raise AssertionError("unreachable")

    @staticmethod
    def _retry_delay(attempt: int, retry_after_hdr: str | None) -> int:
        if retry_after_hdr and retry_after_hdr.isdigit():
            return max(1, min(int(retry_after_hdr), 60))
        return 2 ** (attempt - 1)

    def _get_paginated(self, path: str) -> list[dict[str, Any]]:
        url: str | None = f"{self.api_base}{path}"
        items: list[dict[str, Any]] = []
        while url is not None:
            _, data, link = self._request("GET", url)
            if not isinstance(data, list):
                raise RuntimeError(f"Expected JSON array from {url}, got {type(data).__name__}")
            items.extend(data)
            url = parse_next_link(link, expected_origin=self._origin)
        return items

    def list_tags(self) -> set[str]:
        tags = self._get_paginated(f"/repos/{self.repo}/tags?per_page=100")
        return {item["name"] for item in tags if isinstance(item.get("name"), str)}

    def list_published_releases(self) -> dict[str, list[int]]:
        """返回 `{tag_name: [release_id, ...]}`，跳过 draft 草稿。"""
        releases = self._get_paginated(f"/repos/{self.repo}/releases?per_page=100")
        by_tag: dict[str, list[int]] = {}
        for rel in releases:
            if rel.get("draft"):
                continue
            tag_name = rel.get("tag_name")
            rel_id = rel.get("id")
            if isinstance(tag_name, str) and isinstance(rel_id, int):
                by_tag.setdefault(tag_name, []).append(rel_id)
        return by_tag

    def delete_release(self, release_id: int) -> bool:
        """删除指定 Release；已不存在（404）时返回 False，正常删除返回 True。"""
        url = f"{self.api_base}/repos/{self.repo}/releases/{release_id}"
        try:
            self._request("DELETE", url)
            return True
        except GitHubApiError as exc:
            if exc.status == 404:
                return False
            raise

    def delete_tag(self, tag: str) -> bool:
        """删除指定远端 git tag；已不存在时返回 False，正常删除返回 True。"""
        encoded = urllib.parse.quote(tag, safe="")
        url = f"{self.api_base}/repos/{self.repo}/git/refs/tags/{encoded}"
        try:
            self._request("DELETE", url)
            return True
        except GitHubApiError as exc:
            # GitHub 删除不存在的 ref 返回 422 "Reference does not exist"（偶见 404）。
            if exc.status == 404 or (
                exc.status == 422 and "reference does not exist" in exc.body.lower()
            ):
                return False
            raise


@dataclass
class CleanupExecutionResult:
    deleted_releases: list[str] = field(default_factory=list)
    deleted_tags: list[str] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)


def execute_cleanup(
    client: GitHubClient,
    plan: CleanupPlan,
    remote_tags: AbstractSet[str],
    published_releases_by_tag: dict[str, list[int]],
    dry_run: bool = False,
) -> CleanupExecutionResult:
    """按计划依次删除 release 与 tag。单项失败只记错误并继续，防止重跑时二次误滚。"""
    result = CleanupExecutionResult()

    for tag in plan.to_prune:
        release_ids = published_releases_by_tag.get(tag, [])
        has_tag = tag in remote_tags

        if dry_run:
            parts = []
            if release_ids:
                parts.append(f"release(id={','.join(map(str, release_ids))})")
            if has_tag:
                parts.append("git tag")
            print(f"[dry-run] Would delete {tag}: {', '.join(parts) or 'nothing'}")
            continue

        release_failed = False
        for rel_id in release_ids:
            try:
                if client.delete_release(rel_id):
                    result.deleted_releases.append(tag)
                    print(f"Deleted release {tag} (id={rel_id})")
                else:
                    print(f"Release {tag} (id={rel_id}) already absent; skipped")
            except Exception as exc:  # noqa: BLE001
                release_failed = True
                msg = f"Failed to delete release {tag} (id={rel_id}): {exc}"
                print(f"::error::{msg}", file=sys.stderr)
                result.errors.append(msg)

        # 若 release 删除失败，不继续删它的 tag，避免把 release 变成无 tag 的悬空条目。
        if release_failed:
            continue

        if has_tag:
            try:
                if client.delete_tag(tag):
                    result.deleted_tags.append(tag)
                    print(f"Deleted git tag {tag}")
                else:
                    print(f"Git tag {tag} already absent; skipped")
            except Exception as exc:  # noqa: BLE001
                msg = f"Failed to delete git tag {tag}: {exc}"
                print(f"::error::{msg}", file=sys.stderr)
                result.errors.append(msg)

    return result


def format_step_summary(
    plan: CleanupPlan,
    result: CleanupExecutionResult | None,
    threshold: int,
    prune_batch: int,
    current_tag: str | None,
    dry_run: bool,
) -> str:
    lines = ["### Outdated Release & Tag Cleanup", ""]
    if current_tag:
        lines.append(f"- **Current release**: `{current_tag}`")
    lines.append(f"- **Policy**: when count >= {threshold}, prune oldest {prune_batch}")

    if plan.skipped_reason:
        lines.append(f"- **Status**: Skipped ({plan.skipped_reason})")
        return "\n".join(lines) + "\n"

    lines.append(f"- **Formal versions counted**: {plan.total_considered}")
    if not plan.to_prune:
        lines.append(
            f"- **Status**: No cleanup needed ({plan.total_considered} < {threshold})"
        )
        return "\n".join(lines) + "\n"

    pruned_range = (
        f"`{plan.to_prune[0]}` .. `{plan.to_prune[-1]}`"
        if len(plan.to_prune) > 1
        else f"`{plan.to_prune[0]}`"
    )
    kept_range = (
        f"`{plan.kept[0]}` .. `{plan.kept[-1]}`"
        if len(plan.kept) > 1
        else (f"`{plan.kept[0]}`" if plan.kept else "none")
    )

    if dry_run:
        lines.append(f"- **Mode**: Dry run (no deletions performed)")
        lines.append(f"- **Would prune ({len(plan.to_prune)})**: {pruned_range}")
    else:
        assert result is not None
        lines.append(
            f"- **Pruned ({len(plan.to_prune)} versions)**: {pruned_range} "
            f"(deleted {len(result.deleted_releases)} releases, {len(result.deleted_tags)} tags)"
        )
        if result.errors:
            lines.append(f"- **Errors ({len(result.errors)})**:")
            for err in result.errors:
                lines.append(f"  - {err}")

    lines.append(f"- **Kept ({len(plan.kept)} versions)**: {kept_range}")
    return "\n".join(lines) + "\n"


def write_step_summary(markdown: str) -> None:
    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if not summary_path:
        return
    with open(summary_path, "a", encoding="utf-8") as fh:
        fh.write(markdown)


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Rolling cleanup for outdated GitHub releases and git tags."
    )
    parser.add_argument(
        "--current-tag",
        default=os.environ.get("CURRENT_TAG") or None,
        help="Tag of the release just published (e.g. v0.1.14). Optional for manual dry-run.",
    )
    parser.add_argument(
        "--threshold",
        type=int,
        default=DEFAULT_THRESHOLD,
        help=f"Trigger cleanup when formal version count reaches this number (default: {DEFAULT_THRESHOLD}).",
    )
    parser.add_argument(
        "--prune-batch",
        type=int,
        default=DEFAULT_PRUNE_BATCH,
        help=f"Number of oldest versions pruned per batch (default: {DEFAULT_PRUNE_BATCH}).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print what would be deleted without deleting anything.",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv)

    repo = os.environ.get("GITHUB_REPOSITORY", "").strip()
    token = os.environ.get("GITHUB_TOKEN", "").strip()
    api_base = os.environ.get("GITHUB_API_URL", DEFAULT_API_URL).strip() or DEFAULT_API_URL

    if not repo:
        print("Error: GITHUB_REPOSITORY environment variable is required.", file=sys.stderr)
        return 1
    if not token:
        print("Error: GITHUB_TOKEN environment variable is required.", file=sys.stderr)
        return 1

    client = GitHubClient(repo=repo, token=token, api_base=api_base)
    remote_tags = client.list_tags()
    published_releases = client.list_published_releases()

    plan = build_cleanup_plan(
        remote_tags=remote_tags,
        published_releases_by_tag=published_releases,
        current_tag=args.current_tag,
        threshold=args.threshold,
        prune_batch=args.prune_batch,
    )

    if plan.skipped_reason:
        print(f"Skipping cleanup: {plan.skipped_reason}")
        write_step_summary(
            format_step_summary(plan, None, args.threshold, args.prune_batch, args.current_tag, args.dry_run)
        )
        return 0

    if not plan.to_prune:
        print(
            f"No cleanup needed: {plan.total_considered} formal versions "
            f"(threshold is {args.threshold})."
        )
        write_step_summary(
            format_step_summary(plan, None, args.threshold, args.prune_batch, args.current_tag, args.dry_run)
        )
        return 0

    print(
        f"Found {plan.total_considered} formal versions (threshold={args.threshold}); "
        f"pruning oldest {len(plan.to_prune)} ({plan.to_prune[0]} .. {plan.to_prune[-1]}), "
        f"keeping {len(plan.kept)} ({plan.kept[0]} .. {plan.kept[-1]})."
    )

    result = execute_cleanup(
        client=client,
        plan=plan,
        remote_tags=remote_tags,
        published_releases_by_tag=published_releases,
        dry_run=args.dry_run,
    )

    write_step_summary(
        format_step_summary(plan, result, args.threshold, args.prune_batch, args.current_tag, args.dry_run)
    )

    if result.errors:
        print(f"Cleanup finished with {len(result.errors)} error(s).", file=sys.stderr)
        return 1

    if not args.dry_run:
        print(
            f"Cleanup complete: deleted {len(result.deleted_releases)} release(s) "
            f"and {len(result.deleted_tags)} tag(s); {len(plan.kept)} version(s) kept."
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
