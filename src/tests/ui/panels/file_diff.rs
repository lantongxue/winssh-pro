use std::path::PathBuf;

use gpui_kit::component::Root;
use gpui_kit::{Entity, TestAppContext};

use super::*;

fn temp_file(name: &str, content: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "winssh_file_diff_test_{}_{}",
        std::process::id(),
        name
    ));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(name);
    std::fs::write(&path, content).expect("write temp file");
    path
}

fn spawn_detached_diff_panel<'a>(
    cx: &'a mut TestAppContext,
    left_name: &str,
    left_bytes: Vec<u8>,
    right_name: &str,
    right_bytes: Vec<u8>,
) -> (Entity<FileDiffPanel>, &'a mut gpui_kit::VisualTestContext) {
    cx.update(gpui_kit::init);
    let mut panel_holder: Option<Entity<FileDiffPanel>> = None;

    let (_root, visual_cx) = cx.add_window_view(|window, cx| {
        let dock_area = cx.new(|cx| DockArea::new("test-diff-dock", None, window, cx));
        let left = DiffFileEndpoint::local(format!("/tmp/{left_name}"), None, None);
        let right = DiffFileEndpoint::local(format!("/tmp/{right_name}"), None, None);
        let diff_panel = cx.new(|cx| {
            let mut panel = FileDiffPanel::new_detached(left, right, dock_area.downgrade(), cx);
            panel.finish_load(Ok(left_bytes), Ok(right_bytes), cx);
            panel
        });
        panel_holder = Some(diff_panel.clone());
        Root::new(diff_panel, window, cx)
    });

    let panel = panel_holder.expect("panel created");
    visual_cx.update(|window, cx| window.draw(cx).clear(cx));

    (panel, visual_cx)
}

/// 并发读取本地双文件（真实走 tokio `FileDiffService::read_pair`）。
#[test]
fn read_pair_loads_both_local_files_concurrently() {
    let left_path = temp_file("pair_a.conf", "alpha=1\n");
    let right_path = temp_file("pair_b.conf", "alpha=2\n");

    let (left_res, right_res) = crate::db::runtime().block_on(FileDiffService::read_pair(
        &crate::service::EditorFileService::Local,
        &left_path.to_string_lossy(),
        &crate::service::EditorFileService::Local,
        &right_path.to_string_lossy(),
    ));

    assert_eq!(left_res.expect("read left"), b"alpha=1\n");
    assert_eq!(right_res.expect("read right"), b"alpha=2\n");

    let _ = std::fs::remove_file(&left_path);
    let _ = std::fs::remove_file(&right_path);
}

/// 并排模式下渲染 46px 中缝、应用块到右侧与左侧、支持撤销/重做、对调、单列切换。
#[gpui_kit::test]
fn diff_panel_renders_split_seam_and_applies_hunks_with_undo(cx: &mut TestAppContext) {
    let left_init =
        "worker_processes auto;\nworker_connections 4096;\nerror_log warn;\npid /run/nginx.pid;\n";
    let right_init = "worker_processes auto;\nworker_connections 8192;\nerror_log warn;\nworker_rlimit_nofile 65535;\npid /run/nginx.pid;\n";

    let (panel, cx) = spawn_detached_diff_panel(
        cx,
        "nginx_left.conf",
        left_init.as_bytes().to_vec(),
        "nginx_right.conf",
        right_init.as_bytes().to_vec(),
    );

    // 确认已完成加载且识别出 2 处变更块。
    panel.read_with(cx, |this, _| {
        assert!(matches!(this.read_state, DiffReadState::ReadyText));
        assert_eq!(this.computed.changes.len(), 2);
        assert!(!this.left_dirty);
        assert!(!this.right_dirty);
    });

    // 把第 1 块从左应用到右（仅暂存内存，不写盘）。
    cx.update(|window, cx| {
        panel.update(cx, |this, cx| {
            this.apply_group(0, ApplyDirection::LeftToRight, window, cx);
        });
        window.draw(cx).clear(cx);
    });

    panel.read_with(cx, |this, _| {
        assert!(!this.left_dirty);
        assert!(this.right_dirty, "应用 A→B 后右侧必须标记未保存");
        assert!(this.right_text.contains("worker_connections 4096;"));
        assert_eq!(this.computed.changes.len(), 1);
        assert_eq!(this.undo_stack.len(), 1);
    });

    // 撤销恢复干净状态。
    cx.update(|window, cx| {
        panel.update(cx, |this, cx| this.undo(cx));
        window.draw(cx).clear(cx);
    });
    panel.read_with(cx, |this, _| {
        assert!(!this.right_dirty, "撤销回初始快照后应清除脏标记");
        assert_eq!(this.right_text, right_init);
        assert_eq!(this.computed.changes.len(), 2);
        assert_eq!(this.redo_stack.len(), 1);
    });

    // 重做再次应用并绘制。
    cx.update(|window, cx| {
        panel.update(cx, |this, cx| this.redo(cx));
        window.draw(cx).clear(cx);
    });
    panel.read_with(cx, |this, _| {
        assert!(this.right_dirty);
        assert_eq!(this.computed.changes.len(), 1);
    });

    // 还原右侧回原始快照。
    cx.update(|window, cx| {
        panel.update(cx, |this, cx| this.revert_side(Side::Right, cx));
        window.draw(cx).clear(cx);
    });
    panel.read_with(cx, |this, _| {
        assert!(!this.right_dirty);
        assert_eq!(this.right_text, right_init);
    });

    // 对调左右并切到单列模式渲染，确保两种视图都无异常。
    cx.update(|window, cx| {
        panel.update(cx, |this, cx| {
            this.swap_sides(cx);
            this.set_mode(DiffMode::Unified, cx);
        });
        window.draw(cx).clear(cx);
    });
    panel.read_with(cx, |this, cx| {
        assert_eq!(this.left_text, right_init);
        assert_eq!(this.right_text, left_init);
        assert_eq!(this.diff.read(cx).mode(), DiffMode::Unified);
    });
}

/// 完全一致文件、二进制文件、单侧失败三种边界卡片都能安全渲染且状态准确。
#[gpui_kit::test]
fn diff_panel_renders_identical_binary_and_failed_states(cx: &mut TestAppContext) {
    let same = "server {\n  listen 80;\n}\n";
    let (panel, visual_cx) = spawn_detached_diff_panel(
        cx,
        "same_a.conf",
        same.as_bytes().to_vec(),
        "same_b.conf",
        same.as_bytes().to_vec(),
    );

    panel.read_with(visual_cx, |this, _| {
        assert!(matches!(this.read_state, DiffReadState::ReadyText));
        assert!(this.computed.identical);
        assert!(this.computed.changes.is_empty());
    });

    // 二进制卡片渲染（SHA-256 差异展示）。
    visual_cx.update(|window, cx| {
        panel.update(cx, |this, cx| {
            this.finish_load(
                Ok(vec![0x7f, b'E', b'L', b'F', 0x00, 0x01]),
                Ok(vec![0x7f, b'E', b'L', b'F', 0x00, 0x02]),
                cx,
            );
        });
        window.draw(cx).clear(cx);
    });
    panel.read_with(visual_cx, |this, _| {
        assert!(matches!(
            this.read_state,
            DiffReadState::Binary { same: false, .. }
        ));
    });

    // 单侧失败卡片渲染。
    visual_cx.update(|window, cx| {
        panel.update(cx, |this, cx| {
            this.finish_load(
                Ok(same.as_bytes().to_vec()),
                Err(anyhow::anyhow!("Permission denied")),
                cx,
            );
        });
        window.draw(cx).clear(cx);
    });
    panel.read_with(visual_cx, |this, _| {
        assert!(matches!(
            this.read_state,
            DiffReadState::Failed {
                left_ok: true,
                right_ok: false,
                ..
            }
        ));
    });
}
