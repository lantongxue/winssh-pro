"""scripts/cleanup-releases.py 的单元测试。

运行方式：
  python3 -m unittest discover -s scripts/tests -v
"""

from __future__ import annotations

import importlib.util
import io
import json
import os
import tempfile
import unittest
import urllib.error
from pathlib import Path
from unittest import mock

SCRIPT_PATH = Path(__file__).resolve().parent.parent / "cleanup-releases.py"
_SPEC = importlib.util.spec_from_file_location("cleanup_releases", SCRIPT_PATH)
assert _SPEC is not None and _SPEC.loader is not None
cleanup_releases = importlib.util.module_from_spec(_SPEC)
import sys

sys.modules["cleanup_releases"] = cleanup_releases
_SPEC.loader.exec_module(cleanup_releases)


def make_base20_tags(count: int) -> list[str]:
    """按项目实际「0.0.1..0.0.20 -> 0.1.0..0.1.20 -> 0.2.0..」序列生成测试 tag。"""
    tags: list[str] = []
    major, minor, patch = 0, 0, 1
    for _ in range(count):
        tags.append(f"v{major}.{minor}.{patch}")
        if patch >= 20:
            minor += 1
            patch = 0
        else:
            patch += 1
    return tags


class VersionParsingAndSortingTests(unittest.TestCase):
    def test_parse_version_tag_accepts_formal_semver_only(self) -> None:
        self.assertEqual(cleanup_releases.parse_version_tag("v0.0.1"), (0, 0, 1))
        self.assertEqual(cleanup_releases.parse_version_tag("v0.0.20"), (0, 0, 20))
        self.assertEqual(cleanup_releases.parse_version_tag("v0.1.0"), (0, 1, 0))
        self.assertEqual(cleanup_releases.parse_version_tag("v12.34.56"), (12, 34, 56))

        for invalid in [
            "0.1.0",
            "v0.1",
            "v0.1.0-beta.1",
            "v0.1.0-dev.abc1234",
            "v0.1.0+build1",
            "latest",
            "",
        ]:
            self.assertIsNone(cleanup_releases.parse_version_tag(invalid), invalid)

    def test_sort_version_tags_orders_numerically_across_rollover(self) -> None:
        shuffled = [
            "v0.1.10",
            "v0.0.2",
            "v0.1.0",
            "v0.0.20",
            "v0.0.10",
            "v0.1.2",
            "v0.0.1",
            "v1.0.0",
            "v0.2.0",
            "v0.1.20",
            "v0.1.0-beta.1",
            "not-a-tag",
            "v0.0.20",  # duplicate
        ]
        self.assertEqual(
            cleanup_releases.sort_version_tags(shuffled),
            [
                "v0.0.1",
                "v0.0.2",
                "v0.0.10",
                "v0.0.20",
                "v0.1.0",
                "v0.1.2",
                "v0.1.10",
                "v0.1.20",
                "v0.2.0",
                "v1.0.0",
            ],
        )


class RollingPruneSelectionTests(unittest.TestCase):
    def test_below_threshold_prunes_nothing(self) -> None:
        for count in (0, 1, 10, 19):
            tags = make_base20_tags(count)
            to_prune, kept = cleanup_releases.select_versions_to_prune(tags)
            self.assertEqual(to_prune, [])
            self.assertEqual(kept, tags)

    def test_exact_threshold_20_prunes_oldest_19_keeps_latest_1(self) -> None:
        tags = make_base20_tags(20)  # v0.0.1 .. v0.0.20
        to_prune, kept = cleanup_releases.select_versions_to_prune(tags)
        self.assertEqual(len(to_prune), 19)
        self.assertEqual(to_prune[0], "v0.0.1")
        self.assertEqual(to_prune[-1], "v0.0.19")
        self.assertEqual(kept, ["v0.0.20"])

    def test_current_repo_34_versions_prunes_v0_0_1_to_v0_0_19_keeps_15(self) -> None:
        tags = make_base20_tags(34)  # v0.0.1..v0.0.20 + v0.1.0..v0.1.13
        self.assertEqual(tags[-1], "v0.1.13")

        to_prune, kept = cleanup_releases.select_versions_to_prune(tags)
        self.assertEqual(len(to_prune), 19)
        self.assertEqual(to_prune[0], "v0.0.1")
        self.assertEqual(to_prune[-1], "v0.0.19")
        self.assertEqual(len(kept), 15)
        self.assertEqual(kept[0], "v0.0.20")
        self.assertEqual(kept[-1], "v0.1.13")

    def test_rolling_step_by_step_matches_batch_backlog(self) -> None:
        # 从 34 个版本起逐个发布到 v0.1.18（第 39 个版本）：
        # * v0.1.14（35）清理 19 个，留 16 个（v0.0.20, v0.1.0..v0.1.14）
        # * v0.1.15..v0.1.17（17, 18, 19）不清理
        # * v0.1.18（20）再清理 19 个，只留 v0.1.18
        tags_39 = make_base20_tags(39)
        self.assertEqual(tags_39[-1], "v0.1.18")

        live = tags_39[:34]
        for next_tag in tags_39[34:]:
            live = live + [next_tag]
            to_prune, live = cleanup_releases.select_versions_to_prune(live)
            if next_tag == "v0.1.14":
                self.assertEqual(len(to_prune), 19)
                self.assertEqual(len(live), 16)
            elif next_tag in ("v0.1.15", "v0.1.16", "v0.1.17"):
                self.assertEqual(to_prune, [])
            elif next_tag == "v0.1.18":
                self.assertEqual(len(to_prune), 19)
                self.assertEqual(to_prune[0], "v0.0.20")
                self.assertEqual(to_prune[-1], "v0.1.17")
                self.assertEqual(live, ["v0.1.18"])

        # 如果积压到 39 个一次性跑，最终保留结果必须与逐轮滚动完全一致（路径无关）。
        batch_prune, batch_kept = cleanup_releases.select_versions_to_prune(tags_39)
        self.assertEqual(len(batch_prune), 38)
        self.assertEqual(batch_kept, ["v0.1.18"])

    def test_protected_tag_is_never_pruned(self) -> None:
        tags = make_base20_tags(20)
        to_prune, kept = cleanup_releases.select_versions_to_prune(
            tags, protected_tags={"v0.0.5"}
        )
        self.assertNotIn("v0.0.5", to_prune)
        self.assertEqual(kept, ["v0.0.5", "v0.0.20"])

    def test_invalid_parameters_raise(self) -> None:
        with self.assertRaises(ValueError):
            cleanup_releases.select_versions_to_prune(["v0.0.1"], threshold=1, prune_batch=1)
        with self.assertRaises(ValueError):
            cleanup_releases.select_versions_to_prune(["v0.0.1"], threshold=20, prune_batch=20)
        with self.assertRaises(ValueError):
            cleanup_releases.select_versions_to_prune(["v0.0.1"], threshold=20, prune_batch=0)


class CleanupPlanGuardsTests(unittest.TestCase):
    def test_backfill_of_older_release_is_skipped(self) -> None:
        tags = make_base20_tags(34)
        releases = {t: [i + 1] for i, t in enumerate(tags)}
        plan = cleanup_releases.build_cleanup_plan(
            remote_tags=set(tags),
            published_releases_by_tag=releases,
            current_tag="v0.1.5",
        )
        self.assertIsNotNone(plan.skipped_reason)
        self.assertEqual(plan.to_prune, [])

    def test_backfill_of_latest_release_runs_cleanup(self) -> None:
        tags = make_base20_tags(34)
        releases = {t: [i + 1] for i, t in enumerate(tags)}
        plan = cleanup_releases.build_cleanup_plan(
            remote_tags=set(tags),
            published_releases_by_tag=releases,
            current_tag="v0.1.13",
        )
        self.assertIsNone(plan.skipped_reason)
        self.assertEqual(len(plan.to_prune), 19)
        self.assertEqual(plan.kept[0], "v0.0.20")
        self.assertEqual(plan.kept[-1], "v0.1.13")

    def test_future_unpublished_git_tag_does_not_prune_current_release(self) -> None:
        # 已有 19 个正式版（v0.0.1..v0.0.19），另有人提前推送了尚未发版的 tag v0.0.20。
        # 当 v0.0.19 的发版流程跑清理时，<= v0.0.19 只有 19 个，绝不能把刚发布的 v0.0.19 删掉。
        published_tags = make_base20_tags(19)
        remote_tags = set(published_tags) | {"v0.0.20"}
        releases = {t: [i + 1] for i, t in enumerate(published_tags)}

        plan = cleanup_releases.build_cleanup_plan(
            remote_tags=remote_tags,
            published_releases_by_tag=releases,
            current_tag="v0.0.19",
        )
        self.assertIsNone(plan.skipped_reason)
        self.assertEqual(plan.total_considered, 19)
        self.assertEqual(plan.to_prune, [])

    def test_eventual_consistency_lag_still_counts_current_tag(self) -> None:
        # 刚发布的 v0.0.20 若尚未出现在 GET /releases 与 GET /tags 列表里，
        # 加上 current_tag 后仍能准确凑满 20 个并清理 v0.0.1..v0.0.19。
        older = make_base20_tags(19)
        releases = {t: [i + 1] for i, t in enumerate(older)}
        plan = cleanup_releases.build_cleanup_plan(
            remote_tags=set(older),
            published_releases_by_tag=releases,
            current_tag="v0.0.20",
        )
        self.assertIsNone(plan.skipped_reason)
        self.assertEqual(plan.total_considered, 20)
        self.assertEqual(len(plan.to_prune), 19)
        self.assertEqual(plan.kept, ["v0.0.20"])

    def test_orphan_tags_and_orphan_releases_are_unioned(self) -> None:
        tags = make_base20_tags(20)
        # v0.0.1 只有 tag 没有 release；v0.0.2 只有 release 没有 tag
        remote_tags = set(tags) - {"v0.0.2"}
        releases = {t: [i + 1] for i, t in enumerate(tags) if t != "v0.0.1"}

        plan = cleanup_releases.build_cleanup_plan(
            remote_tags=remote_tags,
            published_releases_by_tag=releases,
            current_tag="v0.0.20",
        )
        self.assertEqual(plan.total_considered, 20)
        self.assertIn("v0.0.1", plan.to_prune)
        self.assertIn("v0.0.2", plan.to_prune)
        self.assertEqual(plan.kept, ["v0.0.20"])

    def test_prerelease_current_tag_is_skipped(self) -> None:
        tags = make_base20_tags(25)
        plan = cleanup_releases.build_cleanup_plan(
            remote_tags=set(tags),
            published_releases_by_tag={t: [1] for t in tags},
            current_tag="v0.1.5-beta.1",
        )
        self.assertIsNotNone(plan.skipped_reason)
        self.assertEqual(plan.to_prune, [])


class PaginationAndApiTests(unittest.TestCase):
    def test_parse_next_link(self) -> None:
        header = (
            '<https://api.github.com/repositories/1/tags?per_page=100&page=2>; rel="next", '
            '<https://api.github.com/repositories/1/tags?per_page=100&page=5>; rel="last"'
        )
        self.assertEqual(
            cleanup_releases.parse_next_link(header, ("https", "api.github.com")),
            "https://api.github.com/repositories/1/tags?per_page=100&page=2",
        )
        self.assertIsNone(
            cleanup_releases.parse_next_link(
                '<https://api.github.com/repositories/1/tags?page=1>; rel="prev"',
                ("https", "api.github.com"),
            )
        )
        with self.assertRaises(RuntimeError):
            cleanup_releases.parse_next_link(
                '<https://evil.example/tags?page=2>; rel="next"',
                ("https", "api.github.com"),
            )

    def test_execute_cleanup_deletes_release_before_tag_and_continues_on_error(self) -> None:
        call_log: list[tuple[str, object]] = []

        class FakeClient:
            def delete_release(self, release_id: int) -> bool:
                call_log.append(("delete_release", release_id))
                if release_id == 2:
                    raise cleanup_releases.GitHubApiError(500, "/releases/2", "boom")
                return True

            def delete_tag(self, tag: str) -> bool:
                call_log.append(("delete_tag", tag))
                return True

        plan = cleanup_releases.CleanupPlan(
            total_considered=4,
            to_prune=["v0.0.1", "v0.0.2", "v0.0.3", "v0.0.4"],
            kept=["v0.0.5"],
        )
        # v0.0.1: release + tag
        # v0.0.2: release 删除失败 -> 跳过对应 tag 删除，防止悬空 release
        # v0.0.3: 仅 tag（孤儿 tag）
        # v0.0.4: 仅 release（孤儿 release）
        remote_tags = {"v0.0.1", "v0.0.2", "v0.0.3", "v0.0.5"}
        releases = {"v0.0.1": [1], "v0.0.2": [2], "v0.0.4": [4], "v0.0.5": [5]}

        result = cleanup_releases.execute_cleanup(
            client=FakeClient(),  # type: ignore[arg-type]
            plan=plan,
            remote_tags=remote_tags,
            published_releases_by_tag=releases,
            dry_run=False,
        )

        self.assertEqual(
            call_log,
            [
                ("delete_release", 1),
                ("delete_tag", "v0.0.1"),
                ("delete_release", 2),
                ("delete_tag", "v0.0.3"),
                ("delete_release", 4),
            ],
        )
        self.assertEqual(result.deleted_releases, ["v0.0.1", "v0.0.4"])
        self.assertEqual(result.deleted_tags, ["v0.0.1", "v0.0.3"])
        self.assertEqual(len(result.errors), 1)

    def test_dry_run_makes_zero_deletions(self) -> None:
        class PanicClient:
            def delete_release(self, release_id: int) -> bool:
                raise AssertionError("dry-run must not delete releases")

            def delete_tag(self, tag: str) -> bool:
                raise AssertionError("dry-run must not delete tags")

        plan = cleanup_releases.CleanupPlan(
            total_considered=20,
            to_prune=make_base20_tags(19),
            kept=["v0.0.20"],
        )
        result = cleanup_releases.execute_cleanup(
            client=PanicClient(),  # type: ignore[arg-type]
            plan=plan,
            remote_tags=set(make_base20_tags(20)),
            published_releases_by_tag={t: [1] for t in make_base20_tags(20)},
            dry_run=True,
        )
        self.assertEqual(result.deleted_releases, [])
        self.assertEqual(result.deleted_tags, [])
        self.assertEqual(result.errors, [])

    def test_client_handles_pagination_drafts_retries_and_422_missing_ref(self) -> None:
        class FakeResponse:
            def __init__(self, status: int, body: object, headers: dict[str, str] | None = None) -> None:
                self.status = status
                self._raw = b"" if body is None else json.dumps(body).encode("utf-8")
                self.headers = headers or {}

            def read(self) -> bytes:
                return self._raw

            def __enter__(self) -> FakeResponse:
                return self

            def __exit__(self, *args: object) -> None:
                return None

        attempts = {"delete_tag_v0.0.1": 0}

        def fake_urlopen(req: object, timeout: int = 30) -> FakeResponse:
            method = req.get_method()  # type: ignore[attr-defined]
            url = req.full_url  # type: ignore[attr-defined]
            if method == "GET" and url.endswith("/tags?per_page=100"):
                return FakeResponse(
                    200,
                    [{"name": "v0.0.1"}],
                    {"Link": '<https://api.github.com/repos/o/r/tags?per_page=100&page=2>; rel="next"'},
                )
            if method == "GET" and url.endswith("/tags?per_page=100&page=2"):
                return FakeResponse(200, [{"name": "v0.0.2"}])
            if method == "GET" and url.endswith("/releases?per_page=100"):
                return FakeResponse(
                    200,
                    [
                        {"id": 10, "tag_name": "v0.0.1", "draft": False},
                        {"id": 11, "tag_name": "v0.0.3", "draft": True},
                    ],
                )
            if method == "DELETE" and url.endswith("/git/refs/tags/v0.0.1"):
                attempts["delete_tag_v0.0.1"] += 1
                if attempts["delete_tag_v0.0.1"] == 1:
                    raise urllib.error.HTTPError(
                        url, 502, "Bad Gateway", {}, io.BytesIO(b"temporary")
                    )
                return FakeResponse(204, None)
            if method == "DELETE" and url.endswith("/git/refs/tags/v0.0.99"):
                raise urllib.error.HTTPError(
                    url,
                    422,
                    "Unprocessable Entity",
                    {},
                    io.BytesIO(b'{"message": "Reference does not exist"}'),
                )
            if method == "DELETE" and url.endswith("/releases/999"):
                raise urllib.error.HTTPError(url, 404, "Not Found", {}, io.BytesIO(b"Not Found"))
            raise AssertionError(f"Unexpected request: {method} {url}")

        sleeps: list[int] = []
        client = cleanup_releases.GitHubClient(repo="o/r", token="tok", sleep_fn=sleeps.append)

        with mock.patch("urllib.request.urlopen", side_effect=fake_urlopen):
            self.assertEqual(client.list_tags(), {"v0.0.1", "v0.0.2"})
            # draft release (v0.0.3) 必须被忽略
            self.assertEqual(client.list_published_releases(), {"v0.0.1": [10]})
            # 第一次 502 自动重试并在第二次成功
            self.assertTrue(client.delete_tag("v0.0.1"))
            self.assertEqual(sleeps, [1])
            # 已不存在的 tag（422）与 release（404）返回 False，不抛错
            self.assertFalse(client.delete_tag("v0.0.99"))
            self.assertFalse(client.delete_release(999))

    def test_main_writes_step_summary_and_prunes_expected_versions(self) -> None:
        tags = make_base20_tags(35)  # 模拟下次发 v0.1.14 时的状态
        releases = {t: [i + 1] for i, t in enumerate(tags)}
        deleted_releases: list[int] = []
        deleted_tags: list[str] = []

        class StubClient:
            def __init__(self, repo: str, token: str, api_base: str) -> None:
                pass

            def list_tags(self) -> set[str]:
                return set(tags)

            def list_published_releases(self) -> dict[str, list[int]]:
                return releases

            def delete_release(self, release_id: int) -> bool:
                deleted_releases.append(release_id)
                return True

            def delete_tag(self, tag: str) -> bool:
                deleted_tags.append(tag)
                return True

        with tempfile.TemporaryDirectory() as tmpdir:
            summary_file = os.path.join(tmpdir, "summary.md")
            env = {
                "GITHUB_REPOSITORY": "lantongxue/winssh-pro",
                "GITHUB_TOKEN": "test-token",
                "GITHUB_STEP_SUMMARY": summary_file,
            }
            with (
                mock.patch.dict(os.environ, env, clear=False),
                mock.patch.object(cleanup_releases, "GitHubClient", StubClient),
            ):
                rc = cleanup_releases.main(["--current-tag", "v0.1.14"])

            self.assertEqual(rc, 0)
            self.assertEqual(len(deleted_releases), 19)
            self.assertEqual(deleted_tags[0], "v0.0.1")
            self.assertEqual(deleted_tags[-1], "v0.0.19")
            summary = Path(summary_file).read_text(encoding="utf-8")
            self.assertIn("`v0.0.1` .. `v0.0.19`", summary)
            self.assertIn("`v0.0.20` .. `v0.1.14`", summary)


if __name__ == "__main__":
    unittest.main()
