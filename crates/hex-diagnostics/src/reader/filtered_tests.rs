use super::*;
use std::fmt::Write as _;
use std::fs;

fn event(sequence: usize, category: &str, time: u128, message: &str) -> String {
    format!(
        "event level=info category={category} unix_nanos={time} elapsed_nanos=1 sequence={sequence} truncated=false message=\"{message}\"\n"
    )
}

#[test]
fn filtered_snapshot_reaches_matches_outside_the_current_page_in_retained_order() {
    let dir = crate::tests::fixture();
    let path = dir.join("session.log");
    let mut old = "session_started log_schema=3 segment=0 build=fixture\n".to_owned();
    old.push_str(&event(1, "audio", 1, "keep First"));
    old.push_str(&event(2, "audio", 2, "noise"));
    old.push_str(&event(3, "ui", 2, "KEEP"));
    let mut current = "session_started log_schema=3 segment=1 build=fixture\n".to_owned();
    // Cross the real page limit with minimal parseable events in both segments.
    for sequence in 4..=MAX_LINES {
        let segment = if sequence <= MAX_LINES / 2 {
            &mut old
        } else {
            &mut current
        };
        writeln!(
            segment,
            "event unix_nanos=2 elapsed_nanos=1 sequence={sequence} message=\"\""
        )
        .unwrap();
    }
    fs::write(path.with_extension("1.log"), old).unwrap();
    current.push_str(&event(MAX_LINES + 1, "audio", 4, "Keep last"));
    fs::write(&path, current).unwrap();
    let page = read_session_page(&path, 0).unwrap();
    assert!(page.has_older);
    assert_eq!(page.snapshot.lines.len(), MAX_LINES);
    assert!(
        !page
            .snapshot
            .lines
            .iter()
            .any(|line| line.text.contains("keep First"))
    );
    let result = read_session_filtered(
        &path,
        &LogFilter {
            category: Some("audio"),
            text: Some("KEEP"),
            ..LogFilter::default()
        },
    )
    .unwrap();
    assert_eq!((result.matching_events, result.omitted_lines), (2, 0));
    assert!(result.snapshot.warnings.is_empty());
    let events: Vec<_> = result
        .snapshot
        .lines
        .iter()
        .filter_map(|line| line.event.as_ref())
        .collect();
    assert_eq!(
        events
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [1, (MAX_LINES + 1) as u64]
    );
    assert!(
        result
            .snapshot
            .lines
            .iter()
            .any(|line| line.text.contains("keep First"))
    );
    assert!(result.snapshot.header.unwrap().contains("build=fixture"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn inclusive_absolute_window_and_empty_event_result_keep_original_context() {
    let dir = crate::tests::fixture();
    let path = dir.join("session.log");
    let mut text = "session_started log_schema=3 segment=0\n".to_owned();
    for (index, time) in [10, 20, 30, 40].into_iter().enumerate() {
        text.push_str(&event(index + 1, "audio", time, "Take original CASE"));
    }
    text.push_str("diagnostics_loss queue_full=1\nolder untyped context\n");
    fs::write(&path, &text).unwrap();
    let result = read_session_filtered(
        &path,
        &LogFilter {
            level: None,
            category: Some("audio"),
            text: Some("take"),
            since_unix_nanos: Some(20),
            until_unix_nanos: Some(30),
        },
    )
    .unwrap();
    assert_eq!(result.matching_events, 2);
    let times: Vec<_> = result
        .snapshot
        .lines
        .iter()
        .filter_map(|line| line.event.as_ref().map(|event| event.unix_nanos))
        .collect();
    assert_eq!(times, [20, 30]);
    assert!(
        result
            .snapshot
            .lines
            .iter()
            .any(|line| line.text.ends_with("Take original CASE\""))
    );
    let empty = read_session_filtered(
        &path,
        &LogFilter {
            category: Some("plugin"),
            ..LogFilter::default()
        },
    )
    .unwrap();
    assert_eq!((empty.matching_events, empty.omitted_lines), (0, 0));
    assert_eq!(empty.snapshot.lines.len(), 3);
    assert!(
        empty
            .snapshot
            .lines
            .iter()
            .any(|line| line.text.starts_with("diagnostics_loss"))
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        text,
        "reading never changes logs"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn export_limits_report_omissions_and_still_scan_later_loss_and_truncation() {
    let dir = crate::tests::fixture();
    let path = dir.join("session.log");
    let mut text = "session_started log_schema=3 segment=0\n".to_owned();
    for sequence in 1..=600 {
        match sequence {
            270 => text.push_str(&event(sequence, "ui", 1, "option drag")),
            271 => text.push_str(
                &event(sequence, "ui", 1, "refused").replace("level=info", "level=error"),
            ),
            _ => text.push_str(&event(sequence, "audio", 1, &"x".repeat(4096))),
        }
    }
    text.push_str("event level=warn category=audio unix_nanos=2 elapsed_nanos=1 sequence=602 truncated=true message=\"late truncation\"\npartial final line");
    fs::write(&path, &text).unwrap();
    let result = read_session_filtered(&path, &LogFilter::default()).unwrap();
    assert_eq!(result.matching_events, 601);
    let retained: Vec<_> = result
        .snapshot
        .lines
        .iter()
        .filter_map(|line| line.event.as_ref().map(|event| event.sequence))
        .collect();
    assert!(retained.windows(2).any(|pair| pair == [270, 271]));
    assert_eq!(retained.last(), Some(&602));
    assert!(retained.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(result.snapshot.lines.len() + result.omitted_lines, 602);
    assert!(result.omitted_lines > 0);
    assert!(
        result
            .snapshot
            .lines
            .iter()
            .map(|line| line.text.len() + 1)
            .sum::<usize>()
            <= FILTERED_TEXT_LIMIT
    );
    for reason in ["export limit", "sequence", "truncated", "incomplete"] {
        assert!(
            result
                .snapshot
                .warnings
                .iter()
                .any(|warning| warning.contains(reason)),
            "{reason}: {:?}",
            result.snapshot.warnings
        );
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    fs::write(&path, "\n".repeat(MAX_LINES + 1)).unwrap();
    let lines = read_session_filtered(&path, &LogFilter::default()).unwrap();
    assert_eq!(
        (lines.snapshot.lines.len(), lines.omitted_lines),
        (MAX_LINES, 1)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unreadable_segments_and_invalid_filters_refuse_without_claiming_complete_export() {
    let dir = crate::tests::fixture();
    let path = dir.join("session.log");
    assert!(read_session_filtered(&path, &LogFilter::default()).is_err());
    fs::write(
        &path,
        b"session_started log_schema=3 segment=0\ninvalid \xff\n",
    )
    .unwrap();
    let result = read_session_filtered(&path, &LogFilter::default()).unwrap();
    assert!(
        result
            .snapshot
            .warnings
            .iter()
            .any(|warning| warning.contains("utf-8"))
    );
    fs::create_dir(path.with_extension("1.log")).unwrap();
    assert!(
        read_session_filtered(&path, &LogFilter::default())
            .unwrap_err()
            .to_string()
            .contains("session.1.log")
    );
    let query = "x".repeat(FILTER_QUERY_LIMIT + 1);
    for filter in [
        LogFilter {
            text: Some(&query),
            ..LogFilter::default()
        },
        LogFilter {
            since_unix_nanos: Some(2),
            until_unix_nanos: Some(1),
            ..LogFilter::default()
        },
    ] {
        assert_eq!(
            read_session_filtered(&path, &filter).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn severity_level_filter_selects_at_or_above_threshold_while_retaining_context() {
    let dir = crate::tests::fixture();
    let path = dir.join("session.log");
    let mut text = "session_started log_schema=3 segment=0\n".to_owned();
    for (seq, level, msg) in [
        (1, "error", "audio failed"),
        (2, "warn", "plugin slow"),
        (3, "info", "opened project"),
        (4, "debug", "cache hit"),
        (5, "trace", "tick"),
    ] {
        text.push_str(&format!(
            "event level={level} category=audio unix_nanos={seq} elapsed_nanos={seq} sequence={seq} truncated=false message=\"{msg}\"\n"
        ));
    }
    text.push_str("diagnostics_loss queue_full=1\n");
    fs::write(&path, &text).unwrap();

    let errors = read_session_filtered(
        &path,
        &LogFilter {
            level: Some(Level::Error),
            ..LogFilter::default()
        },
    )
    .unwrap();
    assert_eq!(errors.matching_events, 1);
    assert!(
        errors
            .snapshot
            .lines
            .iter()
            .any(|l| l.text.contains("audio failed"))
    );
    assert!(
        errors
            .snapshot
            .lines
            .iter()
            .any(|l| l.text.starts_with("diagnostics_loss"))
    );

    let warn_plus = read_session_filtered(
        &path,
        &LogFilter {
            level: Some(Level::Warn),
            ..LogFilter::default()
        },
    )
    .unwrap();
    assert_eq!(warn_plus.matching_events, 2);
    let levels: Vec<&str> = warn_plus
        .snapshot
        .lines
        .iter()
        .filter_map(|l| l.event.as_ref().map(|e| e.level.as_str()))
        .collect();
    assert_eq!(levels, ["error", "warn"]);

    let info_plus = read_session_filtered(
        &path,
        &LogFilter {
            level: Some(Level::Info),
            ..LogFilter::default()
        },
    )
    .unwrap();
    assert_eq!(info_plus.matching_events, 3);

    fs::remove_dir_all(dir).unwrap();
}
