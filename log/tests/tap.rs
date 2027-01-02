//! What may leave a device is a table: an event outside it, a field outside its row and an
//! occurrence its row does not ask for never reach the tap.

use zutalk_log::{
    Id, Level, Limits, Reported, TAP_QUEUE_EVENTS, TELEMETRY, Value, error, files, info,
    reportable, warn,
};

fn tapped(say: impl FnOnce()) -> (Vec<Reported>, u64, String) {
    let dir = tempfile::tempdir().unwrap();
    let (scope, guard) = files(dir.path(), "zutalk", Level::Debug, Limits::default()).unwrap();
    let tap = guard.tap().unwrap();
    assert!(guard.tap().is_none(), "a log has one tap");
    {
        let _entered = scope.enter();
        say();
    }
    let (events, lost) = (tap.take(usize::MAX), tap.lost());
    drop(guard);
    (events, lost, std::fs::read_to_string(dir.path().join("zutalk.jsonl")).unwrap())
}

#[test]
fn only_the_rows_of_the_table_reach_the_tap() {
    let (events, lost, text) = tapped(|| {
        info!("app.start", version = "0.9.40", os = "macos", arch = "aarch64", level = "info");
        info!("recording.start", rec = Id("19a3f0c2b7e00d4c1f2"), lanes = 2u8);
        info!("lane.link", lane = 0u8, from = "Connecting", to = "Live", why = "");
        error!("app.panic", thread = Id("tape"), file = Id("core/src/capture/tape.rs"), line = 7);
        warn!("shell.main_thread.stalled", waited_ms = 2100u64);
    });
    assert_eq!(lost, 0);
    let codes: Vec<&str> = events.iter().map(|event| event.event).collect();
    assert_eq!(codes, ["app.start", "app.panic", "shell.main_thread.stalled"]);
    assert_eq!(
        events[0].fields.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        ["version", "os", "arch"],
        "a field outside the row stays on the device"
    );
    assert_eq!(events[1].fields[2], ("line", Value::I64(7)));
    assert!(events.windows(2).all(|pair| pair[0].seq < pair[1].seq));
    assert_eq!(text.lines().count(), 5, "the file still holds every line");
}

#[test]
fn an_occurrence_the_row_does_not_ask_for_stays_on_the_device() {
    let (events, _, _) = tapped(|| {
        info!("task.end", tree = "core", task = "hub", code = "done", ran_ms = 4u64);
        error!("task.end", tree = "core", task = "hub", code = "panic", ran_ms = 4u64);
        info!("notice.said", code = "copied");
        info!("notice.said", code = "disk", rec = Id("19a3f0c2b7e00d4c1f2"));
        info!("recording.end", rec = Id("19a3f0c2b7e00d4c1f2"), code = "done", ms = 9u64);
        error!("recording.end", rec = Id("19a3f0c2b7e00d4c1f2"), code = "audio.stalled", ms = 9u64);
        info!("index.open", mode = "existing", why = "ok", rows = 40u64, ms = 3u64);
        warn!("index.open", mode = "rebuilt", why = "corrupt", rows = 40u64, ms = 3u64);
    });
    let said: Vec<String> = events
        .iter()
        .map(|event| {
            let fields: Vec<String> = event
                .fields
                .iter()
                .map(|(name, value)| match value {
                    Value::Text(text) => format!("{name}={text}"),
                    Value::U64(n) => format!("{name}={n}"),
                    other => format!("{name}={other:?}"),
                })
                .collect();
            format!("{} {}", event.event, fields.join(" "))
        })
        .collect();
    assert_eq!(
        said,
        [
            "task.end tree=core task=hub code=panic ran_ms=4",
            "notice.said code=disk",
            "recording.end code=audio.stalled ms=9",
            "index.open mode=rebuilt why=corrupt",
        ]
    );
}

#[test]
fn a_full_tap_drops_and_counts_and_nothing_waits() {
    let (events, lost, text) = tapped(|| {
        for n in 0..TAP_QUEUE_EVENTS as u64 + 40 {
            warn!("shell.main_thread.stalled", waited_ms = n);
        }
    });
    assert_eq!(events.len(), TAP_QUEUE_EVENTS);
    assert_eq!(lost, 40);
    assert_eq!(text.lines().count(), TAP_QUEUE_EVENTS + 40);
}

#[test]
fn a_line_read_back_from_a_file_passes_the_same_table() {
    let (live, _, text) = tapped(|| {
        error!("app.panic", thread = Id("unnamed"), file = Id("src/lib.rs"), line = 12);
        info!("recording.start", rec = Id("19a3f0c2b7e00d4c1f2"), lanes = 2u8);
        error!("capture.end", why = "asleep");
    });
    let read: Vec<Reported> = text.lines().filter_map(Reported::read).collect();
    assert_eq!(read.len(), 2);
    assert_eq!(read[1].event, "capture.end");
    assert_eq!((read[0].seq, read[1].seq), (live[0].seq, live[1].seq));
    assert_eq!(read[0].fields.len(), 3);
    assert!(
        Reported::read(r#"{"t_ms":1,"seq":1,"level":"error","event":"app.panic","file":"a b"}"#)
            .is_some_and(|event| event.fields.is_empty())
    );
    assert!(Reported::read(r#"{"t_ms":1,"seq":1,"level":"info","event":"app.panic"}"#).is_none());
    assert!(Reported::read("not a line").is_none());
}

#[test]
fn every_row_names_a_code_and_plain_fields_once() {
    for (at, row) in TELEMETRY.iter().enumerate() {
        assert!(zutalk_log::is_code(row.event), "{}", row.event);
        let same = TELEMETRY.iter().filter(|other| other.event == row.event).count();
        assert_eq!((same, reportable(row.event).unwrap().event), (1, row.event));
        assert!(row.fields.iter().all(|field| zutalk_log::is_plain(field) && !field.is_empty()));
        assert!(!row.fields.contains(&"rec") && !row.fields.contains(&"window"), "{at}");
        if let Some((field, values)) = row.only {
            assert!(row.fields.contains(&field) && !values.is_empty(), "{}", row.event);
        }
    }
    assert!(reportable("lane.link").is_none());
}
