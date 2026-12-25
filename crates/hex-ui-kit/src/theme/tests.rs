use super::{
    elements::{element_hue, resolve_element_colors},
    palette::{ThemeTokens, lighten, locked_marker_colors_for, mix},
    *,
};

#[test]
fn sections_share_clip_selection_lift_outline_and_legible_labels() {
    let theme = ActiveTheme::default();
    for identity in hex_project::ElementColor::ALL {
        for hovered in [false, true] {
            let normal = section_colors(theme, identity, false, hovered);
            let selected = section_colors(theme, identity, true, hovered);
            assert_eq!(selected.0, arrangement_clip_body_fill(normal.0, true));
            assert_eq!(selected.2, theme.color(PaletteRole::Primary));
            assert!(contrast_ratio(selected.0, selected.1) >= 4.5);
            assert_eq!(
                section_focus_ink(theme, identity) >> 8,
                element_colors(theme, identity).accent
            );
            assert_eq!(
                section_focus_background_tint(theme, identity),
                element_colors(theme, identity).accent
            );
            assert!(
                (0.05..=0.25).contains(&SECTION_FOCUS_BACKGROUND_TINT_OPACITY),
                "focused section background wash stays legible over grid bands"
            );
        }
    }
}

#[test]
fn section_focus_border_colors_are_distinct_and_legible_across_themes() {
    let defaults = hex_preferences::ThemePreferences::default();
    let backgrounds = [0x1b1b1b, 0x182029, 0x808080, 0xf5f0e6, 0xffffff];
    let primaries = [
        0x3b95df, // default blue
        0xff5555, // red
        0xff7455, // coral red
        0xc33737, // deep red
        0x38c172, // green
        0xf5dc48, // yellow/gold
    ];
    for background in backgrounds {
        let is_mid = background == 0x808080;
        for primary in primaries {
            let prefs = hex_preferences::ThemePreferences {
                background: hex_preferences::RgbColor::new(
                    (background >> 16) as u8,
                    (background >> 8) as u8,
                    background as u8,
                ),
                primary: hex_preferences::RgbColor::new(
                    (primary >> 16) as u8,
                    (primary >> 8) as u8,
                    primary as u8,
                ),
                ..defaults
            };
            let theme = ActiveTheme::from_preferences(prefs);
            assert_eq!(
                section_focus_border_color(theme, SectionFocusBorder::Default),
                None
            );
            let clean =
                section_focus_border_color(theme, SectionFocusBorder::FilteredClean).unwrap();
            let dirty =
                section_focus_border_color(theme, SectionFocusBorder::FilteredDirty).unwrap();
            let ready =
                section_focus_border_color(theme, SectionFocusBorder::ReadyToFilter).unwrap();
            assert_eq!(clean, theme.color(PaletteRole::Primary));
            assert_ne!(clean, dirty, "bg={background:06x} primary={primary:06x}");
            assert_ne!(clean, ready, "bg={background:06x} primary={primary:06x}");
            assert_ne!(dirty, ready, "bg={background:06x} primary={primary:06x}");
            if !is_mid {
                let surface = theme.color(PaletteRole::Surface);
                assert!(
                    contrast_ratio(dirty, surface) >= 3.0,
                    "dirty={dirty:06x} surface={surface:06x} bg={background:06x}"
                );
                assert!(
                    contrast_ratio(ready, surface) >= 3.0,
                    "ready={ready:06x} surface={surface:06x} bg={background:06x}"
                );
            }
        }
    }
}

#[test]
fn fade_handle_feedback_stays_distinct_when_highlights_match() {
    let defaults = hex_preferences::ThemePreferences::default();
    let theme = ActiveTheme::from_preferences(hex_preferences::ThemePreferences {
        secondary: defaults.primary,
        ..defaults
    });
    let idle = fade_handle_style(theme, FadeHandleState::Idle);
    let hover = fade_handle_style(theme, FadeHandleState::Hover);
    let active = fade_handle_style(theme, FadeHandleState::Active);
    assert_ne!(idle, hover);
    assert_ne!(hover, active);
    assert_ne!(idle, active);
    assert_eq!(hover.stroke >> 8, defaults.primary.packed());
    assert_eq!(active.stroke >> 8, defaults.primary.packed());
    assert!((hover.fill & 255) < (active.fill & 255));
}

#[test]
fn waveform_hues_contrast_with_each_actual_clip_backdrop() {
    for background in [0x000000, 0x101010, 0x2a1438, 0x808080, 0xf5f0e6, 0xffffff] {
        let colors = hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(
                (background >> 16) as u8,
                (background >> 8) as u8,
                background as u8,
            ),
            ..hex_preferences::ThemePreferences::default()
        };
        let tokens = ThemeTokens::from_preferences(colors);
        for identity in hex_project::ElementColor::ALL {
            let index = identity as usize;
            let inks = tokens.clip_waveform_inks[index];
            let hue = tokens.elements[index].accent;
            for (ink, fill) in [(inks.source, tokens.surface), (inks.events, tokens.clip)] {
                assert!(
                    contrast_ratio(ink, fill) >= 3.0,
                    "{identity:?}: {ink:06x}/{fill:06x}"
                );
                assert_ne!(ink, 0);
                assert_ne!(ink, 0xffffff);
            }
            for selected in [false, true] {
                for (inks, fill) in [
                    (inks.muted, tokens.muted_clip_fills[index]),
                    (inks.accent, hue),
                ] {
                    let fill = arrangement_clip_body_fill(fill, selected);
                    let ink = inks[usize::from(selected)];
                    assert!(
                        contrast_ratio(ink, fill) >= 3.0,
                        "{identity:?}: {ink:06x}/{fill:06x}"
                    );
                    assert!(contrast_ratio(waveform_ink_for_fill(fill), fill) >= 3.0);
                }
                let ink = tokens.inactive_waveform_inks[usize::from(selected)];
                assert_eq!(ink >> 16, (ink >> 8) & 255);
                assert_eq!(ink >> 16, ink & 255);
                let fill = arrangement_clip_activity_body_fill(
                    tokens.inactive_clip_fills[hex_project::ElementColor::Gray as usize][0],
                    selected,
                    false,
                );
                assert!((1.5..3.0).contains(&contrast_ratio(ink, fill)));
            }
        }
    }
}

#[test]
fn locked_marker_pulse_stays_red_and_visible_against_light_and_dark_surfaces() {
    for surface in [0x000000, 0x202020, 0xffffff] {
        let normal = readable_text(surface, 0xffffff);
        let [rest, peak] = locked_marker_colors_for(surface, normal);
        assert_ne!(rest, peak);
        for blend in [0.0, 0.5, 1.0] {
            let locked = mix(rest, peak, blend);
            assert!(locked >> 16 > ((locked >> 8) & 0xff));
            assert!(locked >> 16 > (locked & 0xff));
            assert!(contrast_ratio(locked, normal) >= 1.5);
            assert!(contrast_ratio(locked, surface) >= 3.0);
        }
    }
}

#[test]
fn text_lowercases_app_text_but_keeps_marked_paths_exact() {
    let message = format!(
        "Project Changed Outside Hex At {}",
        hex_text::verbatim("/Users/Me/My Songs/Live Set.hex")
    );
    assert_eq!(
        text(message).as_ref(),
        "project changed outside hex at /Users/Me/My Songs/Live Set.hex"
    );
    let ascii: String = (0..=127).map(char::from).collect();
    let expected = hex_text::plain(&hex_text::lowercase_outside_verbatim(&ascii));
    assert_eq!(text(ascii).as_ref(), expected);
    let path = "/Mixed\u{2069}Case/Output.WAV";
    let message = format!("Open {}", hex_text::verbatim(path));
    assert_eq!(text(message).as_ref(), format!("open {path}"));
}

#[test]
fn default_palette_keeps_the_four_shipped_roles_and_readable_derived_tokens() {
    let defaults = hex_preferences::ThemePreferences::default();
    let theme = ActiveTheme::from_preferences(defaults);
    assert_eq!(
        theme.color(PaletteRole::Background),
        defaults.background.packed()
    );
    assert_eq!(theme.color(PaletteRole::Text), defaults.text.packed());
    assert_eq!(theme.color(PaletteRole::Primary), defaults.primary.packed());
    assert_eq!(
        theme.color(PaletteRole::Secondary),
        defaults.secondary.packed()
    );
    assert_eq!(track_selection_fill(theme), 0xa4ccd7);
    assert_eq!(TRACK_SELECTION_OPACITY, 0.10);
    assert_eq!(workspace_panel_style(theme).surface, 0x202020);
    assert_eq!(workspace_gutter_fill(theme), 0x121212);
    assert_eq!(theme.color(PaletteRole::ClipOutline), 0x000000);
    assert!(colors_are_legible(defaults));
    assert!(
        contrast_ratio(
            theme.color(PaletteRole::ClipFill),
            theme.color(PaletteRole::ClipText)
        ) >= 4.5
    );
    assert!(
        contrast_ratio(
            theme.color(PaletteRole::Secondary),
            theme.color(PaletteRole::OnSecondary)
        ) >= 4.5
    );
    for surface in [
        PaletteRole::Background,
        PaletteRole::Surface,
        PaletteRole::Raised,
    ] {
        for ink in [PaletteRole::Text, PaletteRole::Muted] {
            assert!(
                contrast_ratio(theme.color(surface), theme.color(ink)) >= 4.5,
                "{ink:?} must remain WCAG AA legible on {surface:?}"
            );
        }
    }
}

#[test]
fn graphite_defaults_are_neutral_and_recording_errors_ignore_custom_highlights() {
    let defaults = hex_preferences::ThemePreferences::default();
    let theme = ActiveTheme::from_preferences(defaults);
    for role in [
        PaletteRole::Background,
        PaletteRole::Surface,
        PaletteRole::Raised,
        PaletteRole::Hover,
        PaletteRole::Border,
        PaletteRole::Text,
        PaletteRole::Muted,
    ] {
        let rgb = theme.color(role);
        assert_eq!((rgb >> 16) & 255, (rgb >> 8) & 255);
        assert_eq!((rgb >> 8) & 255, rgb & 255);
    }
    assert_eq!(theme.color(PaletteRole::Primary), 0x3b95df);
    assert_eq!(theme.color(PaletteRole::Secondary), 0x75baff);
    let recording = theme.color(PaletteRole::Recording);
    let error = theme.color(PaletteRole::Error);
    let warning = theme.color(PaletteRole::Warning);
    let success = theme.color(PaletteRole::Success);
    assert!(contrast_ratio(recording, theme.color(PaletteRole::Background)) >= 3.0);
    for role in [
        PaletteRole::Error,
        PaletteRole::Warning,
        PaletteRole::Success,
    ] {
        for surface in [
            PaletteRole::Background,
            PaletteRole::Surface,
            PaletteRole::Raised,
        ] {
            assert!(
                contrast_ratio(theme.color(role), theme.color(surface)) >= 4.5,
                "{role:?} must remain WCAG AA legible on {surface:?}"
            );
        }
    }
    assert_ne!(error, warning);
    assert_ne!(error, success);
    assert_ne!(warning, success);
    assert_ne!(warning, theme.color(PaletteRole::Primary));
    assert_ne!(success, theme.color(PaletteRole::Primary));
    let custom = hex_preferences::ThemePreferences {
        primary: hex_preferences::RgbColor::new(0x90, 0xdd, 0x60),
        ..defaults
    };
    let custom_theme = ActiveTheme::from_preferences(custom);
    assert_eq!(preferences_in(custom_theme), custom);
    assert_eq!(custom_theme.color(PaletteRole::Recording), recording);
    assert_eq!(custom_theme.color(PaletteRole::Error), error);
    assert_eq!(custom_theme.color(PaletteRole::Warning), warning);
    assert_eq!(custom_theme.color(PaletteRole::Success), success);
    assert_ne!(custom_theme.color(PaletteRole::Primary), recording);
    assert_eq!(control_style(custom_theme).invalid, error);

    let light_theme = ActiveTheme::from_preferences(hex_preferences::ThemePreferences {
        background: hex_preferences::RgbColor::new(0xf2, 0xf2, 0xf2),
        text: hex_preferences::RgbColor::new(0x1a, 0x1a, 0x1a),
        ..defaults
    });
    for role in [
        PaletteRole::Error,
        PaletteRole::Warning,
        PaletteRole::Success,
    ] {
        for surface in [
            PaletteRole::Background,
            PaletteRole::Surface,
            PaletteRole::Raised,
        ] {
            assert!(
                contrast_ratio(light_theme.color(role), light_theme.color(surface)) >= 4.5,
                "{role:?} must remain WCAG AA legible on light {surface:?}"
            );
        }
    }
}

#[test]
fn clip_outline_follows_custom_background() {
    let theme = ActiveTheme::from_preferences(hex_preferences::ThemePreferences {
        background: hex_preferences::RgbColor::new(0x80, 0x70, 0x60),
        ..hex_preferences::ThemePreferences::default()
    });
    assert_eq!(theme.color(PaletteRole::ClipOutline), 0x16120e);
}

#[test]
fn time_selection_is_a_near_white_band_that_keeps_clip_content_legible() {
    let theme = ActiveTheme::default();
    let fill = time_selection_fill(theme);
    let over = |base: u32| mix(base, fill, TIME_SELECTION_OPACITY);
    assert!(contrast_ratio(fill, 0xffffff) < 1.15);
    let background = theme.color(PaletteRole::Background);
    assert!(contrast_ratio(over(background), background) >= 3.0);
    assert!(
        contrast_ratio(
            over(theme.color(PaletteRole::ClipFill)),
            over(theme.color(PaletteRole::ClipText))
        ) >= 2.5
    );
    assert!(
        contrast_ratio(
            over(theme.color(PaletteRole::ClipFill)),
            over(theme.color(PaletteRole::Waveform))
        ) >= 2.5
    );
}

#[test]
fn illegible_draft_is_rejected_without_replacing_any_saved_color_role() {
    let selected = hex_preferences::ThemePreferences {
        background: hex_preferences::RgbColor::new(30, 30, 30),
        text: hex_preferences::RgbColor::new(31, 31, 31),
        primary: hex_preferences::RgbColor::new(200, 80, 60),
        secondary: hex_preferences::RgbColor::new(40, 180, 190),
        ..hex_preferences::ThemePreferences::default()
    };
    assert!(!colors_are_legible(selected));
    let before = hex_preferences::ThemePreferences::default();
    assert_ne!(selected, before);
    let theme = ActiveTheme::from_preferences(before);
    assert_eq!(preferences_in(theme), before);
    assert_eq!(
        color_in(theme, PaletteRole::Primary),
        before.primary.packed()
    );
}

#[test]
fn inactive_clip_surfaces_recede_into_background_and_labels_remain_legible() {
    for background in [0x101010, 0x1b1b1b, 0xf5f0e6, 0x2a1438] {
        let theme = ActiveTheme::from_preferences(hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(
                (background >> 16) as u8,
                (background >> 8) as u8,
                background as u8,
            ),
            ..hex_preferences::ThemePreferences::default()
        });
        let text = theme.color(PaletteRole::Text);
        for selected in [false, true] {
            let neutral = clip_activity_fill(
                theme,
                hex_project::ElementColor::Gray,
                hex_project::ClipFlavor::Muted,
                selected,
                false,
            );
            assert_eq!(neutral >> 16, neutral & 0xff);
            assert_eq!((neutral >> 8) & 0xff, neutral & 0xff);
            assert!(contrast_ratio(neutral, readable_text(neutral, text)) >= 4.5);
            for color in hex_project::ElementColor::ALL {
                let inactive_muted = clip_activity_fill(
                    theme,
                    color,
                    hex_project::ClipFlavor::Muted,
                    selected,
                    false,
                );
                let inactive_accent = clip_activity_fill(
                    theme,
                    color,
                    hex_project::ClipFlavor::Accent,
                    selected,
                    false,
                );
                assert_eq!(
                    inactive_muted, inactive_accent,
                    "both flavors share one subdued muted fill"
                );
                assert!(
                    contrast_ratio(inactive_muted, readable_text(inactive_muted, text)) >= 4.5,
                    "muted label must stay legible on {background:06x} for {color:?}"
                );
                assert_eq!(
                    arrangement_clip_activity_body_fill(
                        clip_activity_fill(
                            theme,
                            color,
                            hex_project::ClipFlavor::Muted,
                            false,
                            false,
                        ),
                        selected,
                        false,
                    ),
                    inactive_muted,
                    "selected arrangement body fill matches clip_activity_fill"
                );
                for flavor in [
                    hex_project::ClipFlavor::Muted,
                    hex_project::ClipFlavor::Accent,
                ] {
                    assert_eq!(
                        clip_activity_fill(theme, color, flavor, selected, true),
                        clip_fill(theme, color, flavor, selected)
                    );
                }
            }
        }
        // Inactive clips must recede closer to the theme background than vivid active clips.
        let red_active = clip_activity_fill(
            theme,
            hex_project::ElementColor::Red,
            hex_project::ClipFlavor::Accent,
            false,
            true,
        );
        let red_inactive = clip_activity_fill(
            theme,
            hex_project::ElementColor::Red,
            hex_project::ClipFlavor::Accent,
            false,
            false,
        );
        assert!(
            contrast_ratio(red_inactive, background) < contrast_ratio(red_active, background),
            "inactive red ({red_inactive:06x}) should sit closer to background ({background:06x}) than active ({red_active:06x})"
        );
        assert_ne!(
            clip_activity_fill(
                theme,
                hex_project::ElementColor::Gray,
                hex_project::ClipFlavor::Muted,
                false,
                false
            ),
            clip_activity_fill(
                theme,
                hex_project::ElementColor::Gray,
                hex_project::ClipFlavor::Muted,
                true,
                false
            )
        );
        // Inactive outlines stay strictly neutral.
        for role in [
            PaletteRole::ClipOutline,
            PaletteRole::Primary,
            PaletteRole::Text,
        ] {
            let outline = clip_activity_outline(theme, false, role);
            assert_eq!(outline >> 16, outline & 0xff);
            assert_eq!((outline >> 8) & 0xff, outline & 0xff);
        }
        // Inactive clip names and MIDI note previews recede to neutral gray while
        // staying distinct from the muted fill across dark and light themes.
        for selected in [false, true] {
            let fill = clip_activity_fill(
                theme,
                hex_project::ElementColor::Cyan,
                hex_project::ClipFlavor::Accent,
                selected,
                false,
            );
            let full = clip_activity_text(theme, fill, true);
            let muted = clip_activity_text(theme, fill, false);
            assert_eq!(muted >> 16, muted & 0xff);
            assert_eq!((muted >> 8) & 0xff, muted & 0xff);
            assert!(
                contrast_ratio(muted, fill) < contrast_ratio(full, fill),
                "muted clip title must be dimmer than active title on {background:06x}"
            );
            assert!(
                contrast_ratio(muted, fill) >= 2.0,
                "muted clip title must stay quietly readable on {background:06x}"
            );
            let (active_note_rgb, active_note_opacity) = clip_note_preview_ink(theme, fill, true);
            let (muted_note_rgb, muted_note_opacity) = clip_note_preview_ink(theme, fill, false);
            let preferred = theme.color(PaletteRole::ClipText);
            if contrast_ratio(preferred, fill) >= 3.0 {
                assert_eq!(active_note_rgb, preferred);
            }
            assert!(contrast_ratio(active_note_rgb, fill) >= 3.0);
            assert_eq!(active_note_opacity, 1.0);
            assert_eq!(muted_note_rgb >> 16, muted_note_rgb & 0xff);
            assert_eq!((muted_note_rgb >> 8) & 0xff, muted_note_rgb & 0xff);
            assert_eq!(muted_note_opacity, clip_detail_opacity(false));
        }
    }
}

#[test]
fn clip_flavors_remain_distinct_selected_and_legible_across_theme_surfaces() {
    let defaults = hex_preferences::ThemePreferences::default();
    let mut weakest = f32::INFINITY;
    for surface in [
        defaults.background.packed(),
        0x000000,
        0xf5f0e6,
        0x2a1438,
        0x808080,
    ] {
        let theme = ActiveTheme::from_preferences(hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(
                (surface >> 16) as u8,
                (surface >> 8) as u8,
                surface as u8,
            ),
            ..defaults
        });
        for hue in hex_project::ElementColor::ALL {
            let colors = element_colors(theme, hue);
            for selected in [false, true] {
                let regular = clip_fill(theme, hue, hex_project::ClipFlavor::Muted, selected);
                let accent = clip_fill(theme, hue, hex_project::ClipFlavor::Accent, selected);
                let separation = contrast_ratio(regular, accent);
                assert_eq!(
                    accent,
                    if selected {
                        lighten(colors.accent, 22)
                    } else {
                        colors.accent
                    }
                );
                let channels = |color: u32| [color >> 16 & 255, color >> 8 & 255, color & 255];
                let saturation = |color| {
                    let c = channels(color);
                    let max = *c.iter().max().unwrap() as f32;
                    let min = *c.iter().min().unwrap() as f32;
                    (max - min) / max
                };
                assert!(
                    channels(regular)
                        .into_iter()
                        .zip(channels(accent))
                        .all(|(muted, accent)| muted < accent),
                    "muted clips must be darker for {hue:?}"
                );
                if hue == hex_project::ElementColor::Gray {
                    assert_eq!(saturation(regular), 0.0);
                    assert_eq!(saturation(accent), 0.0);
                } else {
                    assert!(
                        saturation(regular) > saturation(accent),
                        "muted clips must be more saturated for {hue:?}"
                    );
                }
                weakest = weakest.min(separation);
                for (fill, cell_text) in
                    [(regular, colors.muted_text), (accent, colors.accent_text)]
                {
                    assert!(contrast_ratio(fill, 0x000000) >= 4.5);
                    assert!(contrast_ratio(fill, cell_text) >= 4.5);
                    assert!(
                        contrast_ratio(fill, readable_text(fill, defaults.text.packed())) >= 4.5
                    );
                }
            }
        }
    }
    assert!(
        weakest >= 1.35,
        "weakest regular/accent separation: {weakest:.4}:1"
    );
}

#[test]
fn verbatim_preserves_mixed_case_user_and_file_names_inside_lowercase_chrome() {
    let track = hex_text::verbatim("LeadVox_Bus A");
    let scene = hex_text::verbatim("Chorus Intro II");
    let ret = hex_text::verbatim("PlateReverb_FX");
    let file = hex_text::verbatim("Kick_909_Final.WAV");
    assert_eq!(text(&track).as_ref(), "LeadVox_Bus A");
    assert_eq!(text(&scene).as_ref(), "Chorus Intro II");
    assert_eq!(
        text(format!("Send To {ret} · dB")).as_ref(),
        "send to PlateReverb_FX · db"
    );
    assert_eq!(
        text(format!("Locate {file}")).as_ref(),
        "locate Kick_909_Final.WAV"
    );
    assert_eq!(
        text(format!("Gain · {track} · Static Fallback 100%")).as_ref(),
        "gain · LeadVox_Bus A · static fallback 100%"
    );
}

#[test]
fn neutral_markers_do_not_inherit_custom_surface_tint() {
    let default_elements = hex_preferences::ElementPalette::default();
    for surface in [0x000000, 0x202020, 0xf5f0e6, 0x2a1438] {
        let colors = resolve_element_colors(
            hex_project::ElementColor::Gray,
            default_elements.gray.packed(),
            surface,
        );
        for fill in [colors.muted, colors.accent] {
            assert_eq!(fill >> 16 & 255, fill >> 8 & 255);
            assert_eq!(fill >> 8 & 255, fill & 255);
            assert!(contrast_ratio(fill, 0x000000) >= 4.5);
        }
    }
}

#[test]
fn both_flavors_keep_ink_legible_and_identities_distinct() {
    let theme = ActiveTheme::default();
    let mut hues = std::collections::BTreeSet::new();
    for identity in hex_project::ElementColor::ALL {
        let colors = element_colors(theme, identity);
        assert!(hues.insert(colors.accent));
        assert_ne!(colors.muted, colors.accent);
        assert!(contrast_ratio(colors.muted, colors.muted_text) >= 4.5);
        assert!(contrast_ratio(colors.accent, colors.accent_text) >= 4.5);
        assert!(contrast_ratio(colors.muted, 0x000000) >= 4.5);
        assert!(
            contrast_ratio(
                resolve_element_colors(
                    identity,
                    element_hue(hex_preferences::ElementPalette::default(), identity),
                    0x000000
                )
                .muted,
                0x000000
            ) >= 4.5
        );
    }
    assert_eq!(hues.len(), 10);
}

#[test]
fn modal_backdrop_adapts_alpha_to_theme_surface_brightness() {
    let dark = modal_backdrop(ActiveTheme::default());
    assert!(dark.a > 0.45 && dark.a <= 0.55);
    assert_eq!((dark.r, dark.g, dark.b), (0.0, 0.0, 0.0));
}

#[cfg(feature = "ui-test-support")]
#[gpui::test]
fn active_theme_global_isolates_distinct_gpui_apps(
    first: &mut gpui::TestAppContext,
    second: &mut gpui::TestAppContext,
) {
    let light = hex_preferences::ThemePreferences {
        background: hex_preferences::RgbColor::new(225, 229, 238),
        text: hex_preferences::RgbColor::new(24, 27, 34),
        primary: hex_preferences::RgbColor::new(145, 25, 45),
        secondary: hex_preferences::RgbColor::new(16, 70, 145),
        ..hex_preferences::ThemePreferences::default()
    };
    let dark = hex_preferences::ThemePreferences::default();

    first.update(|cx| apply_preferences_in(cx, light));
    second.update(|cx| apply_preferences_in(cx, dark));

    assert_eq!(preferences_in(&*first), light);
    assert_eq!(preferences_in(&*second), dark);
    assert_eq!(
        color_in(&*first, PaletteRole::Background),
        light.background.packed()
    );
    assert_eq!(
        color_in(&*second, PaletteRole::Background),
        dark.background.packed()
    );

    let previous = first.update(|cx| inject_test_clip_outline_in(cx, 0x2a4b6c));
    assert_eq!(color_in(&*first, PaletteRole::ClipOutline), 0x2a4b6c);
    assert_eq!(color_in(&*second, PaletteRole::ClipOutline), 0x000000);
    first.update(|cx| cx.set_global(previous));
    assert_eq!(
        color_in(&*first, PaletteRole::ClipOutline),
        ActiveTheme::from_preferences(light).color(PaletteRole::ClipOutline)
    );
}

#[test]
fn custom_element_palette_updates_elements_clips_and_keeps_contrast_legible() {
    let mut custom = hex_preferences::ThemePreferences::default();
    custom.elements.red = hex_preferences::RgbColor::new(0x18, 0x2a, 0x55);
    custom.elements.orange = hex_preferences::RgbColor::new(0xff, 0xaa, 0x20);
    custom.elements.cyan = hex_preferences::RgbColor::new(0x10, 0xf0, 0xd0);
    custom.elements.gray = hex_preferences::RgbColor::new(0x90, 0x80, 0xa0);

    let default_theme = ActiveTheme::default();
    let custom_theme = ActiveTheme::from_preferences(custom);

    assert_ne!(
        element_colors(custom_theme, hex_project::ElementColor::Red).accent,
        element_colors(default_theme, hex_project::ElementColor::Red).accent
    );
    assert_eq!(
        custom_theme.color(PaletteRole::WarmAccent),
        element_colors(custom_theme, hex_project::ElementColor::Orange).accent
    );
    // Dark custom element hue keeps white foreground legible and still distinguishes
    // muted vs accent clip fills.
    let dark_red = element_colors(custom_theme, hex_project::ElementColor::Red);
    assert_eq!(dark_red.accent_text, 0xffffff);
    for theme in [default_theme, custom_theme] {
        for identity in hex_project::ElementColor::ALL {
            let colors = element_colors(theme, identity);
            assert!(contrast_ratio(colors.selected_track, 0) > contrast_ratio(colors.accent, 0));
            assert!(contrast_ratio(colors.selected_track, colors.selected_track_text) >= 4.5);
        }
    }
    assert!(contrast_ratio(dark_red.accent, dark_red.accent_text) >= 4.5);
    assert!(contrast_ratio(dark_red.muted, dark_red.muted_text) >= 4.5);
    let muted_clip = clip_fill(
        custom_theme,
        hex_project::ElementColor::Red,
        hex_project::ClipFlavor::Muted,
        false,
    );
    let accent_clip = clip_fill(
        custom_theme,
        hex_project::ElementColor::Red,
        hex_project::ClipFlavor::Accent,
        false,
    );
    assert_ne!(muted_clip, accent_clip);
    assert!(contrast_ratio(muted_clip, dark_red.muted_text) >= 4.5);
    // Inactive waveform ink remains neutral even when ElementColor::Gray is tinted.
    for selected in [false, true] {
        let ink = clip_waveform_ink(
            custom_theme,
            hex_project::ElementColor::Red,
            ClipWaveformBackground::Arrangement {
                flavor: hex_project::ClipFlavor::Muted,
                selected,
            },
            false,
        );
        assert_eq!(ink >> 16, (ink >> 8) & 255);
        assert_eq!(ink >> 16, ink & 255);
    }
}

#[test]
fn scope_bar_fill_lights_up_on_hover_and_preserves_enabled_disabled_distinction() {
    let palettes = [
        hex_preferences::ThemePreferences::default(),
        hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(225, 229, 238),
            text: hex_preferences::RgbColor::new(24, 27, 34),
            primary: hex_preferences::RgbColor::new(145, 25, 45),
            secondary: hex_preferences::RgbColor::new(16, 70, 145),
            ..hex_preferences::ThemePreferences::default()
        },
    ];
    for palette in palettes {
        let theme = ActiveTheme::from_preferences(palette);
        let enabled_idle = scope_bar_fill(theme, true, false);
        let enabled_hover = scope_bar_fill(theme, true, true);
        let disabled_idle = scope_bar_fill(theme, false, false);
        let disabled_hover = scope_bar_fill(theme, false, true);

        assert_eq!(enabled_idle.color, theme.color(PaletteRole::Primary));
        assert_eq!(enabled_idle.opacity, 0.94);
        assert_eq!(disabled_idle.color, theme.color(PaletteRole::Muted));
        assert_eq!(disabled_idle.opacity, 0.62);

        assert_ne!(enabled_hover, enabled_idle);
        assert!(enabled_hover.opacity > enabled_idle.opacity);
        assert_ne!(disabled_hover, disabled_idle);
        assert!(disabled_hover.opacity > disabled_idle.opacity);
        assert_ne!(enabled_hover.color, disabled_hover.color);
    }
}

#[test]
fn scrollbar_thumb_color_stays_toned_to_theme_surface_instead_of_bright_white() {
    let palettes = [
        hex_preferences::ThemePreferences::default(),
        hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(225, 229, 238),
            text: hex_preferences::RgbColor::new(24, 27, 34),
            primary: hex_preferences::RgbColor::new(145, 25, 45),
            secondary: hex_preferences::RgbColor::new(16, 70, 145),
            ..hex_preferences::ThemePreferences::default()
        },
    ];
    for palette in palettes {
        let theme = ActiveTheme::from_preferences(palette);
        let surface = theme.color(PaletteRole::Surface);
        let idle = scrollbar_thumb_color(theme, false);
        let active = scrollbar_thumb_color(theme, true);

        assert_ne!(
            idle, 0xffffff,
            "idle scrollbar thumb must not snap to white"
        );
        assert_ne!(
            idle, 0x000000,
            "idle scrollbar thumb must not snap to black"
        );
        assert_ne!(
            idle, surface,
            "idle scrollbar thumb remains visible over surface"
        );
        assert!(
            contrast_ratio(surface, idle)
                < contrast_ratio(surface, theme.color(PaletteRole::Muted)),
            "idle scrollbar thumb stays quieter than muted text"
        );
        assert_ne!(active, idle);
        assert_ne!(active, 0xffffff);
    }
}

#[test]
fn overview_waveform_colors_stay_legible_over_dark_light_and_envelope_surfaces() {
    let defaults = hex_preferences::ThemePreferences::default();
    let palettes = [
        defaults,
        hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(0x00, 0x00, 0x00),
            ..defaults
        },
        hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(0x2a, 0x14, 0x38),
            text: hex_preferences::RgbColor::new(0xe8, 0xdf, 0xf0),
            ..defaults
        },
        hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(0xf5, 0xf0, 0xe6),
            text: hex_preferences::RgbColor::new(0x1b, 0x1b, 0x1b),
            primary: hex_preferences::RgbColor::new(0x20, 0x60, 0xa0),
            ..defaults
        },
        hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(0xe1, 0xe5, 0xee),
            text: hex_preferences::RgbColor::new(0x18, 0x1b, 0x22),
            primary: hex_preferences::RgbColor::new(0x91, 0x19, 0x2d),
            ..defaults
        },
        hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(0xff, 0xff, 0xff),
            text: hex_preferences::RgbColor::new(0x1b, 0x1b, 0x1b),
            primary: hex_preferences::RgbColor::new(0x20, 0x60, 0xa0),
            ..defaults
        },
    ];
    for palette in palettes {
        let theme = ActiveTheme::from_preferences(palette);
        let surface = theme.color(PaletteRole::Surface);
        let wave_bg = theme.color(PaletteRole::WaveBackground);
        let primary = theme.color(PaletteRole::Primary);
        let colors = overview_waveform_colors(theme);

        // Active region ink stays clearly legible on surface, wave background,
        // and beneath the sampler's 14% primary ADSR envelope fill.
        assert!(
            contrast_ratio(colors.waveform, surface) >= 4.5,
            "active={:06x} surface={surface:06x}",
            colors.waveform
        );
        assert!(
            contrast_ratio(colors.waveform, wave_bg) >= 4.5,
            "active={:06x} wave_bg={wave_bg:06x}",
            colors.waveform
        );
        let env_surface = mix(surface, primary, 0.14);
        let env_waveform = mix(colors.waveform, primary, 0.14);
        assert!(
            contrast_ratio(env_waveform, env_surface) >= 4.5,
            "env_waveform={env_waveform:06x} env_surface={env_surface:06x}"
        );

        // Inactive trimmed regions remain visible while receding behind active ink.
        assert!(
            contrast_ratio(colors.inactive, wave_bg) >= 2.0,
            "inactive={:06x} wave_bg={wave_bg:06x}",
            colors.inactive
        );
        assert!(
            contrast_ratio(colors.waveform, colors.inactive) >= 3.0,
            "active={:06x} inactive={:06x}",
            colors.waveform,
            colors.inactive
        );
        assert!(
            contrast_ratio(colors.waveform, surface) > contrast_ratio(colors.inactive, wave_bg),
            "active region must be more prominent than trimmed inactive regions"
        );

        // Zero-crossing centerline stays subtle yet distinct from surface.
        assert_ne!(colors.centerline, surface);
        assert!(
            contrast_ratio(colors.centerline, surface) < contrast_ratio(colors.inactive, wave_bg),
            "centerline must stay quieter than inactive waveform ink"
        );
        assert_eq!(colors.overrange, theme.color(PaletteRole::Error));
    }
}

#[test]
fn explicit_clip_colors_override_track_hues_and_keep_detail_visible() {
    use hex_project::{ClipFlavor, ElementColor};
    let theme = ActiveTheme::default();
    for fill in [
        0x000000,
        0xffffff,
        0x0788ff,
        theme.color(PaletteRole::ClipText),
    ] {
        let [_, r, g, b] = fill.to_be_bytes();
        let flavor = ClipFlavor::Rgb([r, g, b]);
        for identity in [ElementColor::Red, ElementColor::Cyan] {
            assert_eq!(clip_fill(theme, identity, flavor, false), fill);
            for selected in [false, true] {
                let body = arrangement_clip_body_fill(fill, selected);
                let ink = clip_waveform_ink(
                    theme,
                    identity,
                    ClipWaveformBackground::Arrangement { flavor, selected },
                    true,
                );
                assert!(contrast_ratio(ink, body) >= 3.0);
                assert!(contrast_ratio(clip_note_preview_ink(theme, body, true).0, body) >= 3.0);
            }
        }
    }
}

#[test]
fn grid_and_ruler_levels_stay_ordered_at_every_zoom_and_palette() {
    use hex_ui_model::musical_time::{GridEmphasis, GridLevel};
    let light = hex_preferences::ThemePreferences {
        background: hex_preferences::RgbColor::new(225, 229, 238),
        text: hex_preferences::RgbColor::new(24, 28, 36),
        ..Default::default()
    };
    let theme = ActiveTheme::default();
    for scale in [1.0, 1.5, 2.0] {
        // Pixel spacing of one sixteenth, from crowded to a single bar in view.
        for sixteenth in [1_u32, 2, 4, 9, 18, 40, 120, 400] {
            let line = |level, ratio| {
                grid_line_style(
                    theme,
                    GridEmphasis {
                        level,
                        spacing_px: sixteenth * ratio,
                    },
                    false,
                    scale,
                )
            };
            let ranks = [
                line(GridLevel::HalfBeat, 1),
                line(GridLevel::Beat, 4),
                line(GridLevel::Bar, 16),
                line(GridLevel::BarGroup, 64),
            ];
            for pair in ranks.windows(2) {
                assert!(pair[0].color.a <= pair[1].color.a, "{ranks:?}");
                assert!(pair[0].width <= pair[1].width, "{ranks:?}");
            }
            if sixteenth >= 9 {
                assert!(ranks[2].color.a >= 1.3 * ranks[1].color.a, "{ranks:?}");
                assert!(ranks[2].width > ranks[1].width, "{ranks:?}");
            }
        }
    }
    // Zooming never jumps a level's weight: a 10% wider spacing is a small step.
    for level in [GridLevel::Beat, GridLevel::Bar, GridLevel::BarGroup] {
        let mut spacing_px = 10;
        while spacing_px < 1_000 {
            let next = spacing_px * 11 / 10;
            let [a, b] = [spacing_px, next].map(|spacing_px| {
                grid_line_style(theme, GridEmphasis { level, spacing_px }, false, 2.0)
                    .color
                    .a
            });
            assert!((b - a).abs() < 0.12, "{level:?} at {spacing_px}px");
            spacing_px = next;
        }
    }
    for palette in [Default::default(), light] {
        let theme = ActiveTheme::from_preferences(palette);
        let background = theme.color(PaletteRole::Surface);
        let tick = |level| {
            ruler_tick_style(
                theme,
                GridEmphasis {
                    level,
                    spacing_px: 200,
                },
                false,
                false,
            )
        };
        let [off_beat, beat, bar] =
            [GridLevel::HalfBeat, GridLevel::Beat, GridLevel::Bar].map(tick);
        assert!(off_beat.font_size < beat.font_size && beat.font_size < bar.font_size);
        let contrast = |style: RulerTickStyle| contrast_ratio(style.label, background);
        assert!(contrast(off_beat) >= 3.0);
        assert!(contrast(beat) > contrast(off_beat) && contrast(bar) > 1.5 * contrast(beat));
        assert_ne!(
            time_grid_band_color(theme, false),
            time_grid_band_color(theme, true)
        );
    }
}

#[test]
fn grid_lines_stay_dark_yet_visible_on_every_background() {
    use hex_ui_model::musical_time::{GridEmphasis, GridLevel};
    // Painted gray level of `ink` over a neutral background, 0 to 255.
    let painted = |ink: gpui::Hsla, background: u32| {
        let level = (background & 0xff) as f32;
        level + (ink.l * 255.0 - level) * ink.a
    };
    let gray = |level| hex_preferences::RgbColor::new(level, level, level);
    let default = hex_preferences::ThemePreferences::default();
    let palette = |background, text| hex_preferences::ThemePreferences {
        background: gray(background),
        text: gray(text),
        ..default
    };
    for (palette, dark) in [
        (default, true),
        (palette(0x27, 0xc3), true),
        (palette(0, 0xd2), true),
        (palette(23, 0xff), true),
        (palette(24, 0xff), true),
        (palette(0x40, 0xf0), true),
        (palette(0xe0, 0x18), false),
        (palette(0xff, 0), false),
    ] {
        let theme = ActiveTheme::from_preferences(palette);
        assert!(
            clip_grid_line_color(theme) & 0xff < 80,
            "bright lines on clips"
        );
        for background in [
            time_grid_band_color(theme, false),
            time_grid_band_color(theme, true),
            theme.color(PaletteRole::Background),
            theme.color(PaletteRole::Surface),
        ] {
            let level = (background & 0xff) as f32;
            let steps = [
                (GridLevel::FineDivision, 24),
                (GridLevel::EighthBeat, 48),
                (GridLevel::QuarterBeat, 96),
                (GridLevel::HalfBeat, 192),
                (GridLevel::Beat, 384),
                (GridLevel::Bar, 1_536),
                (GridLevel::BarGroup, 6_144),
            ]
            .map(|(level, spacing_px)| {
                let emphasis = GridEmphasis { level, spacing_px };
                grid_line_style(theme, emphasis, false, 2.0).color
            })
            .map(|ink| painted(ink, background));
            let context = format!("{steps:?} on {background:06x}");
            let distance = steps.map(|step| (step - level).abs());
            assert!(distance[0] >= 4.0, "finest lines disappear: {context}");
            for pair in distance.windows(2) {
                assert!(pair[1] >= pair[0] + 1.5, "levels merge: {context}");
            }
            if dark {
                assert!(steps.iter().all(|step| *step <= level + 50.0), "{context}");
                assert!(steps.iter().all(|step| *step < 90.0), "{context}");
            } else {
                assert!(distance[6] <= 70.0, "too harsh when light: {context}");
            }
        }
    }
}

#[test]
fn every_beat_division_steps_down_visibly_at_every_zoom() {
    use hex_ui_model::musical_time::GridEmphasis;
    const BEAT: u64 = 1 << 32;
    let user_like = hex_preferences::ThemePreferences {
        background: hex_preferences::RgbColor::new(0x27, 0x26, 0x27),
        ..Default::default()
    };
    for palette in [hex_preferences::ThemePreferences::default(), user_like] {
        let theme = ActiveTheme::from_preferences(palette);
        // 385 px per beat is the reported view: a beat line, a bar line and
        // fifteen divisions between them.
        for beat_px in [48.0, 96.0, 192.0, 385.0, 800.0, 3_000.0] {
            // First position of each rank: sixteenth to whole beat, bar, group.
            let ranks = [1, 2, 4, 8, 16, 64, 256].map(|sixteenths| {
                let emphasis = GridEmphasis::at(
                    i128::from(BEAT / 16 * sixteenths),
                    BEAT,
                    4 * BEAT,
                    beat_px / BEAT as f64,
                );
                grid_line_style(theme, emphasis, false, 2.0)
            });
            for pair in ranks.windows(2) {
                assert!(
                    pair[1].color.a >= pair[0].color.a * 1.12 && pair[1].width >= pair[0].width,
                    "adjacent ranks look alike at {beat_px} px per beat: {ranks:?}"
                );
            }
        }
    }
}
