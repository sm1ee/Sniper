use super::*;

fn journal_of(capture: &TcpCapture) -> PathBuf {
    capture.directory.with_extension("journal")
}

/// A start with the files as a kill at this moment leaves them.
fn killed(capture: &TcpCapture) -> TcpCapture {
    let directory = std::env::temp_dir().join(format!("sniper-tcp-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    for file in std::fs::read_dir(&capture.directory).unwrap() {
        let file = file.unwrap();
        // A save that ends meanwhile takes its temporary file away.
        let _ = std::fs::copy(file.path(), directory.join(file.file_name()));
    }
    let _ = std::fs::copy(journal_of(capture), directory.with_extension("journal"));
    TcpCapture::load(directory)
}

fn bytes_of(record: &TcpConnection) -> [Vec<u8>; 2] {
    [Direction::ClientToServer, Direction::ServerToClient]
        .map(|direction| stream_of(record, direction))
}

#[tokio::test]
async fn an_open_connection_keeps_what_it_read_after_a_kill() {
    let (capture, port) = relaying().await;
    let mut client = send_to(port, b"first").await;
    read_back(&mut client, 5).await;
    client.write_all(b"second").await.unwrap();
    read_back(&mut client, 6).await;
    let _quiet = send_to(port, b"").await;
    let read = std::time::Instant::now();
    let (left, record) = loop {
        let left = killed(&capture);
        let records = left.records().await;
        assert!(!left.status().await.load_error);
        match records.into_iter().find(|record| record.client_bytes == 11) {
            Some(record) => break (left, record),
            None => assert!(
                read.elapsed() < Duration::from_secs(30),
                "nothing that an open connection read is on disk"
            ),
        }
        std::fs::remove_dir_all(&left.directory).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(record.status, "interrupted");
    assert!(record.ended_at.is_none() && !record.durable && record.capture_truncated);
    assert_eq!(bytes_of(&record), [b"firstsecond"; 2]);
    assert_eq!(
        exchange_of(&record),
        [
            (Direction::ClientToServer, b"first".to_vec()),
            (Direction::ServerToClient, b"first".to_vec()),
            (Direction::ClientToServer, b"second".to_vec()),
            (Direction::ServerToClient, b"second".to_vec()),
        ]
    );
    // In its own file from now on, which an older version reads as well.
    assert!(!journal_of(&left).exists());
    let path = left.directory.join(format!("{}.json", record.id));
    let own = read_stored_connection(&path).unwrap();
    assert_eq!(bytes_of(&own), [b"firstsecond"; 2]);
    // The one that was quiet is there as before.
    assert_eq!(left.connection_count(), Some(2));
    // Nothing of one that ended by itself waits in the other file.
    capture.stop().await.unwrap();
    assert!(!journal_of(&capture).exists());
    std::fs::remove_dir_all(&left.directory).unwrap();
    std::fs::remove_dir_all(&capture.directory).unwrap();
}

#[tokio::test]
async fn a_save_that_a_kill_cut_short_costs_only_its_own_bytes() {
    let capture = temporary();
    let open = record();
    let id = open.id;
    assert!(capture.persist(&open).await);
    capture.history.lock().unwrap().records.insert(id, open);
    capture.capture(id, Direction::ClientToServer, b"one");
    assert!(capture.journal.save(false).await);
    let first = std::fs::read(journal_of(&capture)).unwrap();
    capture.capture(id, Direction::ClientToServer, b"two");
    assert!(capture.journal.save(false).await);
    let whole = std::fs::read(journal_of(&capture)).unwrap();
    assert!(whole.starts_with(&first), "a save wrote the file anew");
    for cut in 0..=whole.len() {
        std::fs::write(journal_of(&capture), &whole[..cut]).unwrap();
        // A session that is only read keeps its files.
        let left = TcpCapture::load_read_only(capture.directory.clone());
        assert!(!left.status().await.load_error, "{cut}");
        let read = &bytes_of(&left.records().await[0])[0];
        // Whole without its line end too.
        let expected: &[u8] = match cut {
            cut if cut + 1 >= whole.len() => b"onetwo",
            cut if cut + 1 >= first.len() => b"one",
            _ => b"",
        };
        assert_eq!(read, expected, "{cut}");
        assert_eq!(std::fs::read(journal_of(&capture)).unwrap(), whole[..cut]);
    }
    std::fs::write(journal_of(&capture), &whole[..whole.len() - 2]).unwrap();
    let left = TcpCapture::load(capture.directory.clone());
    assert!(!left.status().await.load_error);
    assert_eq!(bytes_of(&left.records().await[0])[0], b"one");
    assert!(!journal_of(&capture).exists());
    std::fs::remove_dir_all(&capture.directory).unwrap();
}

#[tokio::test]
async fn what_ended_or_was_cleared_does_not_come_back() {
    let (capture, port) = relaying().await;
    let mut ended = send_to(port, b"it ended").await;
    read_back(&mut ended, 8).await;
    let mut open = send_to(port, b"it is open").await;
    read_back(&mut open, 10).await;
    assert!(capture.journal.save(false).await);
    let has = |bytes: &[u8]| {
        let saved = std::fs::read_to_string(journal_of(&capture)).unwrap();
        saved.contains(&STANDARD.encode(bytes))
    };
    assert!(has(b"it ended") && has(b"it is open"));
    drop(ended);
    wait_saved(&capture, 1).await;

    // The record of one that ended counts, not what was saved while it was open.
    let left = killed(&capture);
    let mut statuses: Vec<_> = left
        .summaries()
        .await
        .into_iter()
        .map(|it| it.status)
        .collect();
    statuses.sort();
    assert_eq!(statuses, ["closed", "interrupted"]);

    assert_eq!(capture.clear().await.unwrap(), 1);
    assert!(!has(b"it ended") && has(b"it is open"));

    // After the kill both go, and also with a file that an older version left.
    assert_eq!(left.clear().await.unwrap(), 2);
    std::fs::copy(journal_of(&capture), journal_of(&left)).unwrap();
    let again = TcpCapture::load(left.directory.clone());
    assert_eq!(again.connection_count(), Some(0));
    assert!(!journal_of(&left).exists());
    assert_eq!(std::fs::read_dir(&left.directory).unwrap().count(), 0);

    capture.stop().await.unwrap();
    assert!(!journal_of(&capture).exists());
    // A save that was still to come finds nothing to write.
    assert!(capture.journal.save(false).await);
    assert!(!journal_of(&capture).exists());
    std::fs::remove_dir_all(&left.directory).unwrap();
    std::fs::remove_dir_all(&capture.directory).unwrap();
}

#[tokio::test]
async fn the_file_of_open_connections_stays_small() {
    let capture = temporary();
    let open = |capture: &TcpCapture| {
        let record = record();
        let id = record.id;
        crate::session::write_json(&capture.directory.join(format!("{id}.json")), &record).unwrap();
        capture.history.lock().unwrap().records.insert(id, record);
        id
    };
    let long = open(&capture);
    let part = vec![7; 16 * 1024];
    for _ in 0..4 {
        for _ in 0..128 {
            capture.capture(long, Direction::ClientToServer, &part);
        }
        assert!(capture.journal.save(false).await);
    }
    let length = || std::fs::metadata(journal_of(&capture)).unwrap().len();
    // Base64 of the first 1 MiB, once, though 8 MiB went through.
    let kept = length();
    assert!(kept < 1_450_000, "{kept}");
    // Without a change there is no write.
    assert!(capture.journal.save(false).await);
    assert_eq!(length(), kept);
    for _ in 0..200 {
        let short = open(&capture);
        capture.capture(short, Direction::ServerToClient, &part);
        assert!(capture.journal.save(false).await);
        capture.finish(short, "closed", None).await;
    }
    // Of 200 ended connections, 22 kB each, no more than the open one has.
    let kept = length();
    assert!(kept < 3_200_000, "{kept}");
    let left = killed(&capture);
    let record = left.detail(long).await.unwrap().unwrap();
    assert_eq!(record.status, "interrupted");
    assert_eq!(record.client_bytes, 8 * 1024 * 1024);
    assert_eq!(bytes_of(&record)[0], vec![7; MAX_CAPTURE_BYTES]);
    std::fs::remove_dir_all(&left.directory).unwrap();
    std::fs::remove_dir_all(&capture.directory).unwrap();
    std::fs::remove_file(journal_of(&capture)).unwrap();
}

#[tokio::test]
async fn a_read_before_its_edit_and_one_that_is_held_are_there_after_a_kill() {
    let (capture, port) = relaying().await;
    holding(&capture, None);
    let mut client = send_to(port, b"as read").await;
    wait_paused(&capture, 1).await;
    let id = capture.summaries().await[0].id;
    // Saved while it is held, and again as it ended.
    assert!(capture.journal.save(false).await);
    let held = capture.pending(id).unwrap().items.remove(0);
    let request = DecisionRequest {
        action: DecisionAction::Forward,
        replacement_base64: Some(STANDARD.encode(b"as sent!")),
        expected_revision: held.revision,
    };
    capture.decide(id, held.pending_id, request).await.unwrap();
    assert_eq!(read_back(&mut client, 8).await, b"as sent!");
    client.write_all(b"held").await.unwrap();
    wait_paused(&capture, 1).await;
    assert!(capture.journal.save(false).await);

    let left = killed(&capture);
    let record = left.detail(id).await.unwrap().unwrap();
    assert_eq!(record.status, "interrupted");
    assert_eq!(bytes_of(&record), [b"as sent!"; 2]);
    assert_eq!(record.client_received_bytes, 11);
    let events: Vec<_> = (record.intercept_events.iter())
        .map(|event| {
            let bytes = |encoded: &Option<String>| {
                let encoded = encoded.as_ref()?;
                Some(String::from_utf8(STANDARD.decode(encoded).unwrap()).unwrap())
            };
            (
                event.state.as_str(),
                bytes(&event.original_base64),
                bytes(&event.selected_base64),
                event.written_bytes,
            )
        })
        .collect();
    let some = |text: &str| Some(text.to_string());
    assert_eq!(
        events,
        [
            ("forwarded", some("as read"), some("as sent!"), 8),
            ("cancelled", some("held"), None, 0),
        ]
    );
    capture.stop().await.unwrap();
    std::fs::remove_dir_all(&left.directory).unwrap();
    std::fs::remove_dir_all(&capture.directory).unwrap();
}

#[tokio::test]
async fn a_clear_on_a_full_disk_leaves_nothing_of_what_it_cleared() {
    let (capture, port) = relaying().await;
    let mut ended = send_to(port, b"it ended").await;
    read_back(&mut ended, 8).await;
    let mut open = send_to(port, b"it is open").await;
    read_back(&mut open, 10).await;
    assert!(capture.journal.save(false).await);
    drop(ended);
    wait_saved(&capture, 1).await;

    let journal = journal_of(&capture);
    let full_disks = || crate::store::FULL_DISKS.lock().unwrap();
    full_disks().push(journal.clone());
    assert_eq!(capture.clear().await.unwrap(), 1);
    assert!(!journal.exists());
    full_disks().retain(|full| *full != journal);

    // With room again, the open one is saved whole.
    assert!(capture.journal.save(false).await);
    let left = killed(&capture);
    let records = left.records().await;
    assert_eq!(records.len(), 1);
    assert_eq!(bytes_of(&records[0]), [b"it is open"; 2]);
    capture.stop().await.unwrap();
    std::fs::remove_dir_all(&left.directory).unwrap();
    std::fs::remove_dir_all(&capture.directory).unwrap();
}
