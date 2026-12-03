//! Exercise preview admission and recovery with the bounded desktop channel.
use super::*;
use crate::editor::test_environment::Environment;
use gpui::{AppContext, TestAppContext};
use hex_session::service::Service;

fn editor_window(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<EditorView>) {
    let environment = Environment::new().unwrap();
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(window, cx, service, environment)
            })
        })
        .unwrap();
    (handle, editor)
}

fn reply(request: ReportPreviewRequest, digest: &str) -> ReportPreview {
    let mut envelope = ReportEnvelope::new(2, request.kind, String::new(), request.snapshot, None);
    envelope.digest_text = digest.into();
    ReportPreview::from_envelope(request.id, &envelope, &RedactionContext::default())
}

#[gpui::test]
fn refused_preview_keeps_the_redacted_draft_and_can_retry(cx: &mut TestAppContext) {
    let (handle, editor) = editor_window(cx);
    let (client, worker) = crate::report_channel();
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            view.open_issue_report(window, cx);
            assert!(
                view.settings
                    .issue_report
                    .preview_text
                    .contains("preview unavailable")
            );
            crate::install_report_client(cx, client.clone());
            view.open_issue_report(window, cx);
            let Ok(ReportCommand::Preview(first)) = worker.commands.try_recv() else {
                panic!("opening the report should request a preview");
            };
            while client.send(ReportCommand::FlushOutbox).is_ok() {}
            view.settings.issue_report.summary_lines[0].update(cx, |line, cx| {
                line.set_text("draft plsr_testvalue", cx);
            });
            view.toggle_issue_report_preview(cx);
            let state = &view.settings.issue_report;
            assert!(!matches!(state.preview_status, PreviewStatus::Loading(_)));
            assert!(state.preview_text.contains("draft [redacted-token]"));
            assert!(state.preview_text.contains("preview unavailable"));
            let first_id = first.id;
            worker.deliver_preview(reply(first, "obsolete"));
            view.poll_report(cx);
            assert!(!view.settings.issue_report.preview_text.contains("obsolete"));

            view.settings.issue_report.summary_lines[0].update(cx, |line, cx| {
                line.set_text("updated draft", cx);
            });
            view.refresh_issue_report_preview_local(cx);
            assert!(
                view.settings
                    .issue_report
                    .preview_text
                    .contains("updated draft")
            );
            assert!(
                view.settings
                    .issue_report
                    .preview_text
                    .contains("preview unavailable")
            );

            while worker.commands.try_recv().is_ok() {}
            view.toggle_issue_report_preview(cx);
            view.toggle_issue_report_preview(cx);
            assert!(matches!(
                view.settings.issue_report.preview_status,
                PreviewStatus::Loading(_)
            ));
            let ReportCommand::Preview(retry) = worker.commands.try_recv().unwrap() else {
                panic!("showing the preview again should retry");
            };
            assert_ne!(retry.id, first_id);
            worker.deliver_preview(reply(retry, "current preview"));
            view.poll_report(cx);
            assert!(
                view.settings
                    .issue_report
                    .preview_text
                    .contains("current preview")
            );
            assert!(!matches!(
                view.settings.issue_report.preview_status,
                PreviewStatus::Loading(_)
            ));
        });
    })
    .unwrap();
}

#[gpui::test]
fn diagnostic_preview_tracks_edits_before_and_after_the_reply(cx: &mut TestAppContext) {
    let (handle, editor) = editor_window(cx);
    let (client, worker) = crate::report_channel();
    cx.update(|cx| crate::install_report_client(cx, client));
    let line = cx
        .update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                view.status = format!(
                    "moved file · {}",
                    hex_session::service::text::verbatim("/Music/Lead A.wav")
                );
                view.error = Some(
                    format!(
                        "automation take retained at {}",
                        hex_session::service::text::verbatim("/Sessions/Draft A.Take")
                    )
                    .into(),
                );
                view.open_issue_report(window, cx);
                view.settings.issue_report.summary_lines[0].clone()
            })
        })
        .unwrap();
    let ReportCommand::Preview(req) = worker.commands.try_recv().unwrap() else {
        panic!("expected opening preview");
    };
    assert_eq!(req.snapshot.status, "moved file · /Music/Lead A.wav");
    assert_eq!(
        req.snapshot.last_error.as_deref(),
        Some("automation take retained at /Sessions/Draft A.Take")
    );
    cx.update_window(handle, |_, window, cx| {
        line.update(cx, |line, cx| {
            gpui::EntityInputHandler::replace_text_in_range(line, None, "first draft", window, cx);
        });
    })
    .unwrap();
    worker.deliver_preview(reply(req, "frozen excerpt"));
    editor.update(cx, |view, cx| {
        view.poll_report(cx);
    });
    editor.read_with(cx, |view, _| {
        let text = &view.settings.issue_report.preview_text;
        assert!(text.contains("first draft") && text.contains("frozen excerpt"));
    });
    cx.update_window(handle, |_, window, cx| {
        line.update(cx, |line, cx| {
            line.select_all_text(cx);
            gpui::EntityInputHandler::replace_text_in_range(
                line,
                None,
                "later draft plsr_secret",
                window,
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();
    editor.read_with(cx, |view, _| {
        let text = &view.settings.issue_report.preview_text;
        assert!(text.contains("later draft [redacted-token]") && text.contains("frozen excerpt"));
        assert!(!text.contains("first draft") && !text.contains("plsr_secret"));
    });
    assert!(worker.commands.try_recv().is_err());
}
