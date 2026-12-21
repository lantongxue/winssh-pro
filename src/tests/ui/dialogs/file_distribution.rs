use super::*;

fn target(name: &str) -> Target {
    Target::new(EntityId::from(1), name.into())
}

fn ready(name: &str, exists: bool) -> Target {
    let mut row = target(name);
    assert!(row.begin().is_none());
    row.finish(Ok(DistributionOutcome::Preview(Destination::for_test(
        "/home/user/file",
        exists,
    ))));
    row
}

#[test]
fn only_new_files_are_selected_by_default() {
    assert!(ready("new", false).selected());
    assert!(!ready("old", true).selected());
}

#[test]
fn a_different_path_after_confirmation_requires_another_choice() {
    let mut row = ready("app", false);
    assert!(row.begin().is_some());
    row.finish(Ok(DistributionOutcome::Preview(Destination::for_test(
        "/other/file",
        false,
    ))));
    assert!(matches!(
        row.phase,
        Phase::Ready {
            selected: false,
            changed: true
        }
    ));
    assert!(!row.retryable());
}

#[test]
fn retrying_a_preview_failure_cannot_start_a_write() {
    let mut row = target("app");
    row.begin();
    row.finish(Err(anyhow::anyhow!("offline")));
    assert!(row.retryable());
    assert!(row.begin().is_none());
    assert!(matches!(row.phase, Phase::Checking));
}

#[test]
fn only_failed_upload_can_retry_with_its_original_confirmation() {
    let mut rows = [
        ready("success", false),
        ready("failed", true),
        ready("skipped", true),
    ];
    rows[1].select(true);
    let target = rows[1].destination.clone();
    rows[0].begin();
    rows[0].finish(Ok(DistributionOutcome::Uploaded));
    rows[1].begin();
    rows[1].finish(Err(anyhow::anyhow!("no space")));
    let retried: Vec<_> = rows
        .iter_mut()
        .filter(|row| row.retryable())
        .map(|row| (row.address.clone(), row.begin()))
        .collect();
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].0.as_ref(), "failed");
    assert_eq!(retried[0].1, target);
    assert!(matches!(rows[0].phase, Phase::Uploaded));
    assert!(!rows[2].selected());
    assert!(!rows[1].retryable());
}

#[test]
fn cancellation_does_not_select_previously_unchecked_files() {
    let mut row = ready("app", true);
    assert!(!row.selected());
    row.invalidate();
    row.begin();
    row.finish(Err(anyhow::anyhow!(CANCELED)));
    assert!(row.retryable());
    assert!(row.begin().is_none());
}

/// 只画本地快照，不会发起 SSH 握手。
fn draw_dialog(
    cx: &mut gpui_kit::TestAppContext,
) -> (
    Entity<FileDistributionDialog>,
    &mut gpui_kit::VisualTestContext,
) {
    cx.update(gpui_kit::init);
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let service = crate::db::runtime()
        .block_on(FileDistributionService::new(source))
        .unwrap();
    let (dialog, cx) = cx.add_window_view(|window, cx| {
        let rows = (0..20).map(|ix| target(&format!("web-{ix}"))).collect();
        let mut dialog = FileDistributionDialog::new(
            WeakEntity::new_invalid(),
            "group".into(),
            rows,
            service,
            window,
            cx,
        );
        dialog.rows[0] = ready("new", false);
        dialog.rows[1] = ready("old", true);
        dialog.rows[2] = ready("old2", true);
        dialog.rows[3].phase = Phase::Failed("offline".into());
        dialog.rows[4].phase = Phase::Uploaded;
        dialog
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (dialog, cx)
}

#[gpui_kit::test]
fn bulk_overwrite_only_affects_existing_ready_files(cx: &mut gpui_kit::TestAppContext) {
    let (dialog, cx) = draw_dialog(cx);
    assert!(cx.debug_bounds("file-distribution-host-0").is_some());
    dialog.update(cx, |this, cx| {
        this.rows[0].select(false);
        this.select_existing(true, cx);
        assert!(!this.rows[0].selected());
        assert!(this.rows[1].selected() && this.rows[2].selected());
        assert!(this.rows[3].retryable());
        assert!(matches!(this.rows[4].phase, Phase::Uploaded));
        this.select_existing(false, cx);
        assert!(!this.rows.iter().any(Target::selected));
    });
}

#[gpui_kit::test]
fn editing_the_directory_cancels_old_checks_and_invalidates_confirmations(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (dialog, cx) = draw_dialog(cx);
    let (before, cancel) = dialog.update_in(cx, |this, window, cx| {
        this.rows[1].select(true);
        this.rows[4].phase = Phase::Checking;
        let before = (this.generation, this.cancel.clone());
        this.path.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        before
    });
    // set_value 不发 Change，走用户编辑目录时的真实输入事件。
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_keystrokes("/ t m p");
    dialog.read_with(cx, |this, _| {
        assert!(cancel.is_cancelled());
        assert_ne!(this.generation, before);
        assert_eq!(this.directory, "/tmp");
        assert!(
            this.rows
                .iter()
                .all(|row| matches!(row.phase, Phase::Pending) && row.destination.is_none())
        );
    });
}
