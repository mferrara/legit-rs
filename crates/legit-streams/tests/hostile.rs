//! What no producer should send: missing, duplicated and reserved fields, other versions, entries
//! over the bounds, bytes that aren't UTF-8, and noise. Every case is an error, never a panic.

use legit_streams::{EntryId, Error, Limits, Task, TaskResult};

type Raw = Vec<(Vec<u8>, Vec<u8>)>;

fn raw(fields: &[(&str, &str)]) -> Raw {
    fields
        .iter()
        .map(|(name, value)| (name.as_bytes().to_vec(), value.as_bytes().to_vec()))
        .collect()
}

fn valid_task() -> Vec<(&'static str, &'static str)> {
    vec![
        ("task_id", "app_1"),
        ("model_type", "post"),
        ("model_id", "42"),
        ("task_name", "default"),
        ("model_name", ""),
        ("source", "app"),
        ("v", "1"),
        ("text_data", "hello"),
    ]
}

fn parse_task(fields: &Raw) -> Result<Task, Error> {
    Task::from_raw(fields, &Limits::default())
}

#[test]
fn a_task_without_any_one_required_field_is_refused_naming_it() {
    assert!(parse_task(&raw(&valid_task())).is_ok());
    for missing in ["task_id", "model_type", "model_id", "task_name", "model_name", "source"] {
        let fields: Vec<_> = valid_task().into_iter().filter(|(name, _)| *name != missing).collect();
        assert_eq!(
            parse_task(&raw(&fields)),
            Err(Error::MissingField(missing)),
            "{missing}"
        );
    }
}

#[test]
fn a_task_without_a_version_or_with_an_empty_one_is_version_1() {
    for version in [None, Some("")] {
        let fields: Vec<_> = valid_task()
            .into_iter()
            .filter_map(|(name, value)| match (name, version) {
                ("v", None) => None,
                ("v", Some(version)) => Some((name, version)),
                _ => Some((name, value)),
            })
            .collect();
        let task = parse_task(&raw(&fields)).expect("version 1");
        assert_eq!(task.task_id(), "app_1", "{version:?}");
        assert_eq!(task.get("v"), version, "{version:?}: kept as it was read");
    }
}

#[test]
fn a_task_naming_a_field_twice_is_refused() {
    for duplicate in [("task_id", "app_2"), ("text_data", "again"), ("v", "1")] {
        let mut fields = valid_task();
        fields.push(duplicate);
        assert_eq!(
            parse_task(&raw(&fields)),
            Err(Error::DuplicateField(duplicate.0.to_owned()))
        );
    }
}

#[test]
fn a_task_of_another_version_is_refused() {
    // The error carries a version number as sent, and never anything else of the field...
    for (version, carried) in [
        ("2", "2"),
        ("0", "0"),
        ("01", "01"),
        ("123456789", "123456789"),
        ("1234567890", ""),
        (" ", ""),
        (" 1", ""),
        ("1 ", ""),
        ("1.0", ""),
        ("v1", ""),
        ("secret-token-of-the-producer", ""),
    ] {
        let fields: Vec<_> = valid_task()
            .into_iter()
            .map(|(name, value)| if name == "v" { (name, version) } else { (name, value) })
            .collect();
        assert_eq!(
            parse_task(&raw(&fields)),
            Err(Error::UnsupportedVersion(carried.to_owned())),
            "{version:?}"
        );
    }
}

#[test]
fn a_version_is_checked_before_the_fields_a_later_version_may_not_have() {
    assert_eq!(
        parse_task(&raw(&[("v", "2")])),
        Err(Error::UnsupportedVersion("2".to_owned()))
    );
    assert_eq!(
        parse_task(&raw(&[("task_id", "app_1")])),
        Err(Error::MissingField("model_type"))
    );
}

#[test]
fn a_task_with_an_empty_base_field_is_refused() {
    for empty in ["task_id", "model_type", "model_id", "task_name", "source"] {
        let fields: Vec<_> = valid_task()
            .into_iter()
            .map(|(name, value)| if name == empty { (name, "") } else { (name, value) })
            .collect();
        assert_eq!(parse_task(&raw(&fields)), Err(Error::EmptyField(empty)));
    }
    assert_eq!(Task::builder("", "post", "1").build(), Err(Error::EmptyField("source")));
    assert_eq!(
        Task::builder("app", "", "1").build(),
        Err(Error::EmptyField("model_type"))
    );
    assert_eq!(
        Task::builder("app", "post", "").build(),
        Err(Error::EmptyField("model_id"))
    );
    assert_eq!(
        Task::builder("app", "post", "1").task_name("").build(),
        Err(Error::EmptyField("task_name"))
    );
    // `model_name` may be empty: the worker's default model...
    let fields: Vec<_> = valid_task()
        .into_iter()
        .map(|(name, value)| {
            if name == "model_name" {
                (name, "")
            } else {
                (name, value)
            }
        })
        .collect();
    assert!(parse_task(&raw(&fields)).is_ok());
}

#[test]
fn task_ids_and_sources_keep_to_their_lengths_and_characters() {
    let long_id = "a".repeat(65);
    let long_source = "a".repeat(33);
    for (name, value) in [
        ("task_id", "app:1"),
        ("task_id", "app 1"),
        ("task_id", "\u{e9}"),
        ("task_id", long_id.as_str()),
    ] {
        let fields: Vec<_> = valid_task()
            .into_iter()
            .map(|(field, old)| if field == name { (field, value) } else { (field, old) })
            .collect();
        assert!(
            matches!(parse_task(&raw(&fields)), Err(Error::InvalidValue { ref field, .. }) if field == name),
            "{name} = {value:?}"
        );
    }
    // A worker reads any source that isn't empty, and identity fields of any length within the
    // bounds; a producer sends neither...
    let long_identity = "p".repeat(257);
    for (name, value) in [
        ("source", "App"),
        ("source", "my app"),
        ("source", "\u{e9}t\u{e9}:x"),
        ("source", long_source.as_str()),
        ("model_type", long_identity.as_str()),
        ("model_id", long_identity.as_str()),
        ("task_name", long_identity.as_str()),
    ] {
        let fields: Vec<_> = valid_task()
            .into_iter()
            .map(|(field, old)| if field == name { (field, value) } else { (field, old) })
            .collect();
        let task = parse_task(&raw(&fields)).unwrap_or_else(|error| panic!("{name} = {value:?}: {error}"));
        assert_eq!(task.get(name), Some(value));
    }
    let fields: Vec<_> = valid_task()
        .into_iter()
        .map(|(field, old)| if field == "source" { (field, "") } else { (field, old) })
        .collect();
    assert_eq!(parse_task(&raw(&fields)), Err(Error::EmptyField("source")));
    for built in [
        Task::builder("App", "post", "1").build(),
        Task::builder("app", long_identity.as_str(), "1").build(),
        Task::builder("app", "post", long_identity.as_str()).build(),
        Task::builder("app", "post", "1")
            .task_name(long_identity.as_str())
            .build(),
        Task::builder(long_source.as_str(), "post", "1").build(),
        Task::builder("app", "post", "1").task_id("app:1").build(),
        Task::builder("app", "post", "1").task_id(long_id.as_str()).build(),
        Task::builder("app", "post", "1").reply_to("results:app").build(),
        Task::builder("app", "post", "1")
            .reply_to(format!("results:app:{}", "a".repeat(117)))
            .build(),
    ] {
        assert!(matches!(built, Err(Error::InvalidValue { .. })), "{built:?}");
    }
    let at_cap = Task::builder("a".repeat(32), "p".repeat(256), "i".repeat(256))
        .task_name("n".repeat(256))
        .task_id("b".repeat(64))
        .reply_to(format!("results:app:{}", "a".repeat(116)))
        .build()
        .expect("every value at its cap");
    assert_eq!(at_cap.reply_to().map(str::len), Some(128));
}

#[test]
fn bytes_that_arent_utf8_are_refused_naming_the_field() {
    let mut fields = raw(&valid_task());
    fields.push((b"text_data_2".to_vec(), vec![0xc3, 0x28]));
    assert_eq!(
        parse_task(&fields),
        Err(Error::InvalidUtf8 {
            field: "text_data_2".to_owned()
        })
    );

    let mut fields = raw(&valid_task());
    fields.push((vec![b'b', 0xff, b'd'], b"value".to_vec()));
    assert_eq!(
        parse_task(&fields),
        Err(Error::InvalidUtf8 {
            field: "b\u{fffd}d".to_owned()
        })
    );

    let mut fields = raw(&valid_task());
    fields[0].1 = vec![0xed, 0xa0, 0x80];
    assert_eq!(
        parse_task(&fields),
        Err(Error::InvalidUtf8 {
            field: "task_id".to_owned()
        })
    );
}

#[test]
fn entries_over_the_default_bounds_are_refused() {
    let limits = Limits::default();
    assert_eq!(
        (limits.max_fields, limits.max_field_name, limits.max_entry_bytes),
        (256, 256, 64 * 1024 * 1024)
    );

    let mut fields = raw(&valid_task());
    fields.extend((0..249).map(|n| (format!("extra_{n}").into_bytes(), Vec::new())));
    assert_eq!(fields.len(), 257);
    assert_eq!(
        parse_task(&fields),
        Err(Error::TooLarge {
            what: "fields",
            limit: 256,
            actual: 257
        })
    );
    fields.pop();
    assert!(parse_task(&fields).is_ok(), "256 fields are allowed");

    let mut fields = raw(&valid_task());
    fields.push(("n".repeat(257).into_bytes(), Vec::new()));
    assert_eq!(
        parse_task(&fields),
        Err(Error::TooLarge {
            what: "field name",
            limit: 256,
            actual: 257
        })
    );

    let mut fields = raw(&valid_task());
    let used: usize = fields.iter().map(|(name, value)| name.len() + value.len()).sum();
    let payload = "payload".len();
    fields.push((b"payload".to_vec(), vec![b'x'; limits.max_entry_bytes - used - payload]));
    assert!(parse_task(&fields).is_ok(), "exactly the limit is allowed");
    fields.last_mut().expect("the payload").1.push(b'x');
    assert!(matches!(
        parse_task(&fields),
        Err(Error::TooLarge {
            what: "entry bytes",
            ..
        })
    ));
}

#[test]
fn bounds_can_be_tightened() {
    let limits = Limits {
        max_fields: 8,
        max_field_name: 10,
        max_entry_bytes: 100,
    };
    assert!(Task::from_raw(&raw(&valid_task()), &limits).is_ok());
    let mut fields = raw(&valid_task());
    fields.push((b"x".to_vec(), b"y".to_vec()));
    assert!(matches!(
        Task::from_raw(&fields, &limits),
        Err(Error::TooLarge { what: "fields", .. })
    ));
    let mut fields = raw(&valid_task());
    fields[7].1 = vec![b'a'; 100];
    assert!(matches!(
        Task::from_raw(&fields, &limits),
        Err(Error::TooLarge {
            what: "entry bytes",
            ..
        })
    ));
}

#[test]
fn builders_refuse_reserved_and_repeated_extra_fields() {
    for reserved in [
        "task_id",
        "model_type",
        "model_id",
        "task_name",
        "model_name",
        "source",
        "v",
        "reply_to",
    ] {
        let built = Task::builder("app", "post", "1").field(reserved, "x").build();
        assert_eq!(built, Err(Error::ReservedField(reserved.to_owned())), "{reserved}");
    }
    let built = Task::builder("app", "post", "1")
        .field("a", "1")
        .field("a", "2")
        .build();
    assert_eq!(built, Err(Error::DuplicateField("a".to_owned())));
    // Names starting with `_` are the instance operator's; these two are requeuing workers'...
    for reserved in ["_trace", "_", "requeue_count", "requeued_at"] {
        let built = Task::builder("app", "post", "1").field(reserved, "x").build();
        assert_eq!(built, Err(Error::ReservedField(reserved.to_owned())), "{reserved}");
    }
    // A producer's field names are lowercase snake case, at most 64 bytes...
    let long = "x".repeat(65);
    for name in ["Text", "text-data", "1st", "", "t\u{e9}xt", long.as_str()] {
        let built = Task::builder("app", "post", "1").field(name, "").build();
        assert!(
            matches!(built, Err(Error::InvalidValue { ref field, .. }) if field == name),
            "{name:?}"
        );
    }
    assert!(
        Task::builder("app", "post", "1")
            .field("x".repeat(64), "")
            .field("a1_b", "")
            .build()
            .is_ok()
    );

    for reserved in ["status", "error", "error_type", "worker_id", "processing_ms", "task_id"] {
        let built = TaskResult::success("app_1").field(reserved, "x").build();
        assert_eq!(built, Err(Error::ReservedField(reserved.to_owned())), "{reserved}");
    }
}

#[test]
fn malformed_results_are_refused() {
    let parse = |fields: &[(&str, &str)]| TaskResult::from_raw(&raw(fields), &Limits::default());
    assert_eq!(parse(&[("status", "success")]), Err(Error::MissingField("task_id")));
    assert_eq!(
        parse(&[("task_id", ""), ("status", "success")]),
        Err(Error::EmptyField("task_id"))
    );
    assert_eq!(parse(&[("task_id", "app_1")]), Err(Error::MissingField("status")));
    // Nothing beyond those two is required: not `error`, `error_type`, `worker_id` or
    // `processing_ms`...
    let bare = parse(&[("task_id", "app_1"), ("status", "error")]).expect("a result");
    assert_eq!((bare.error(), bare.error_type()), (None, None));
    for status in ["ok", "", "Success", "ERROR", " error", "failed"] {
        assert!(matches!(
            parse(&[("task_id", "app_1"), ("status", status)]),
            Err(Error::InvalidValue { .. })
        ));
    }
    for ms in ["-1", "1.5", "", "fast", "18446744073709551616"] {
        let result = parse(&[("task_id", "app_1"), ("status", "success"), ("processing_ms", ms)]);
        assert_eq!(result.expect("a result").processing_ms(), None, "{ms:?}");
    }
    // An unknown error type is a failure like any other, not a malformed result...
    let unknown = parse(&[
        ("task_id", "app_1"),
        ("status", "error"),
        ("error_type", "Some New Code"),
    ]);
    assert_eq!(unknown.expect("a result").error_type(), Some("Some New Code"));
    assert_eq!(
        parse(&[("task_id", "app_1"), ("status", "success"), ("status", "error")]),
        Err(Error::DuplicateField("status".to_owned()))
    );
    let mut fields = raw(&[("task_id", "app_1"), ("status", "success")]);
    fields.push((b"embedding".to_vec(), vec![0x80]));
    assert_eq!(
        TaskResult::from_raw(&fields, &Limits::default()),
        Err(Error::InvalidUtf8 {
            field: "embedding".to_owned()
        })
    );
}

#[test]
fn malformed_entry_ids_are_refused() {
    for id in [
        "",
        "1",
        "1-",
        "-1",
        "a-b",
        "1-2-3",
        "1 -2",
        "+1-2",
        "99999999999999999999-0",
        "0x1-0",
    ] {
        assert!(matches!(id.parse::<EntryId>(), Err(Error::InvalidEntryId(_))), "{id:?}");
    }
    assert_eq!(
        "18446744073709551615-0".parse::<EntryId>(),
        Ok(EntryId::new(u64::MAX, 0))
    );
    let long = "9".repeat(10_000);
    let Err(Error::InvalidEntryId(shown)) = long.parse::<EntryId>() else {
        panic!("refused")
    };
    assert!(shown.len() <= 64, "an error quotes a bounded part of the input");
}

#[test]
fn debug_output_never_shows_a_fields_value() {
    let builder = Task::builder("zqsource", "zqtype", "7")
        .task_id("zqtask_01J0000000000000000000000A")
        .task_name("zqname")
        .reply_to("results:zqsource:hash")
        .field("audio_url", "https://files.example.com/a.m4a?signature=secret-token");
    let task = builder.clone().build().expect("a valid task");
    for shown in [format!("{task:?}"), format!("{builder:?}")] {
        assert!(shown.contains("audio_url"), "{shown}");
        // No value: not the payload, nor the task id, the task's name, its source or its types...
        assert!(!shown.contains("secret-token"), "{shown}");
        assert!(!shown.contains("zq"), "{shown}");
    }
    let result = TaskResult::success("app_1")
        .field("result", "private transcript")
        .build()
        .expect("a valid result");
    assert!(!format!("{result:?}").contains("private transcript"));
}

#[test]
fn error_messages_follow_the_crates_style() {
    let errors = [
        Error::Redis("connection refused".to_owned()),
        Error::UnexpectedReply("XADD answered with nil".to_owned()),
        Error::NoGroup {
            stream: "tasks".to_owned(),
            group: "workers".to_owned(),
        },
        Error::MissingField("task_id"),
        Error::EmptyField("source"),
        Error::DuplicateField("v".to_owned()),
        Error::InvalidUtf8 {
            field: "text_data".to_owned(),
        },
        Error::UnsupportedVersion("2".to_owned()),
        Error::InvalidValue {
            field: "status".to_owned(),
            expected: "`success` or `error`",
        },
        Error::ReservedField("status".to_owned()),
        Error::TooLarge {
            what: "fields",
            limit: 1,
            actual: 2,
        },
        Error::InvalidEntryId("x".to_owned()),
        Error::StreamFull {
            stream: "tasks".to_owned(),
            depth: 3,
            target_depth: 3,
        },
        Error::InvalidConfig("`concurrency` is 0".to_owned()),
        Error::Thread("out of memory".to_owned()),
    ];
    for error in errors {
        let message = error.to_string();
        let first = message.chars().next().expect("a message");
        assert!(first.is_lowercase() || first == '`', "{message}");
        assert!(!message.ends_with('.'), "{message}");
    }
}

/// SplitMix64, for noise that is the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: u64) -> usize {
        usize::try_from(self.next() % bound).expect("small")
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next().to_le_bytes()[0]).collect()
    }
}

#[test]
fn noise_never_panics_the_parsers() {
    let mut rng = Rng(7);
    let names = [
        "task_id",
        "model_type",
        "model_id",
        "task_name",
        "model_name",
        "source",
        "v",
        "status",
        "error",
    ];
    for _ in 0..5_000 {
        let fields: Raw = (0..rng.below(12))
            .map(|_| {
                let name = if rng.below(3) == 0 {
                    let len = rng.below(8);
                    rng.bytes(len)
                } else {
                    names[rng.below(names.len() as u64)].as_bytes().to_vec()
                };
                let len = rng.below(6);
                let value = if rng.below(4) == 0 {
                    b"1".to_vec()
                } else {
                    rng.bytes(len)
                };
                (name, value)
            })
            .collect();
        let _ = Task::from_raw(&fields, &Limits::default());
        let _ = TaskResult::from_raw(&fields, &Limits::default());
        let len = rng.below(12);
        let text: String = String::from_utf8_lossy(&rng.bytes(len)).into_owned();
        let _ = text.parse::<EntryId>();
        let _ = legit_streams::is_valid_reply_to(&text);
    }
}
