use crate::text_edit_core::lowercase_utf16_offset;

#[test]
fn unicode_case_expansion_keeps_ime_offsets_in_normalized_query() {
    let raw = "İA";
    let normalized = raw.to_lowercase();
    assert_eq!(normalized, "i\u{307}a");
    assert_eq!(lowercase_utf16_offset(raw, 1), "i\u{307}".len());
    assert_eq!(lowercase_utf16_offset(raw, 2), normalized.len());
}

#[test]
fn supplementary_unicode_offsets_follow_utf16_selection_units() {
    let raw = "🎛A";
    assert_eq!(lowercase_utf16_offset(raw, 1), "🎛".len());
    assert_eq!(lowercase_utf16_offset(raw, 2), "🎛".len());
    assert_eq!(lowercase_utf16_offset(raw, 3), "🎛a".len());
}

#[gpui::test]
fn set_text_and_set_tab_navigation_skip_redundant_notifications(cx: &mut gpui::TestAppContext) {
    use super::{TextInput, TextInputConfig, TextInputKind};
    use crate::{ActionStyle, tests::STYLE};
    use gpui::AppContext;
    use std::{cell::Cell, rc::Rc};

    let input = cx.new(|cx| {
        TextInput::new(
            cx,
            TextInputConfig {
                id: "notify-guard".into(),
                kind: TextInputKind::Value,
                style: STYLE,
                action_style: ActionStyle {
                    background: STYLE.surface,
                    text: STYLE.text,
                    hover_background: STYLE.hover,
                    hover_text: Some(STYLE.hover_text),
                },
                font_family: "Ioskeley Mono".into(),
                placeholder: "placeholder".into(),
                clear_name: "clear".into(),
                clear_glyph: "x".into(),
                max_bytes: 128,
            },
        )
    });
    let notifications = Rc::new(Cell::new(0usize));
    let count = Rc::clone(&notifications);
    let _subscription = cx.update(|app| {
        app.observe(&input, move |_, _| {
            count.set(count.get() + 1);
        })
    });

    // Initial state is empty with caret at 0..0 and tab_navigation == false.
    cx.update(|app| {
        input.update(app, |input, cx| {
            input.set_text("", cx);
            input.set_tab_navigation(false, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(notifications.get(), 0);

    // Changing text notifies once; repeating the same text does not.
    cx.update(|app| {
        input.update(app, |input, cx| input.set_text("bass", cx));
    });
    cx.run_until_parked();
    assert_eq!(notifications.get(), 1);

    cx.update(|app| {
        input.update(app, |input, cx| input.set_text("bass", cx));
    });
    cx.run_until_parked();
    assert_eq!(notifications.get(), 1);

    // Restoring caret/selection from select_all_text notifies once.
    cx.update(|app| {
        input.update(app, |input, cx| input.select_all_text(cx));
    });
    cx.run_until_parked();
    let after_select = notifications.get();
    cx.update(|app| {
        input.update(app, |input, cx| input.set_text("bass", cx));
    });
    cx.run_until_parked();
    assert_eq!(notifications.get(), after_select + 1);

    // Toggling tab_navigation notifies once; repeating the same flag does not.
    let before_tab = notifications.get();
    cx.update(|app| {
        input.update(app, |input, cx| input.set_tab_navigation(true, cx));
    });
    cx.run_until_parked();
    assert_eq!(notifications.get(), before_tab + 1);

    cx.update(|app| {
        input.update(app, |input, cx| input.set_tab_navigation(true, cx));
    });
    cx.run_until_parked();
    assert_eq!(notifications.get(), before_tab + 1);
}
