//! Exercise preview admission and recovery with the bounded desktop channel.
use super::*;
use crate::{ReportPreview, editor::test_environment::Environment};
use gpui::{AppContext, TestAppContext};
use hex_session::service::Service;

#[gpui::test]
fn refused_preview_keeps_the_redacted_draft_and_can_retry(cx: &mut TestAppContext) {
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
            worker.deliver_preview(ReportPreview {
                id: first.id,
                text: "obsolete".into(),
            });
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
            assert_ne!(retry.id, first.id);
            worker.deliver_preview(ReportPreview {
                id: retry.id,
                text: "current preview".into(),
            });
            view.poll_report(cx);
            assert_eq!(view.settings.issue_report.preview_text, "current preview");
            assert!(!matches!(
                view.settings.issue_report.preview_status,
                PreviewStatus::Loading(_)
            ));
        });
    })
    .unwrap();
}
