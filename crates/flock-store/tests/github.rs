use flock_store::FlockStore;

#[test]
fn latest_read_wins_across_connections_and_restart() {
    let home = tempfile::tempdir().unwrap();
    let a = FlockStore::open(home.path()).unwrap();
    let b = FlockStore::open(home.path()).unwrap();
    a.github_map_if_current("/one", "org/repo", 7, None)
        .unwrap();
    b.github_map_if_current("/two", "org/repo", 7, None)
        .unwrap();
    let slow = a.github_begin("/one", 7, 44).unwrap();
    let fast = b.github_begin("/two", 7, 44).unwrap();
    assert!(b.github_finish(&fast, Ok("current"), 10).unwrap());
    assert!(!a.github_finish(&slow, Ok("late"), 11).unwrap());
    assert!(!b.github_finish(&fast, Ok("duplicate"), 12).unwrap());
    drop((a, b));
    let store = FlockStore::open(home.path()).unwrap();
    let rows = store.github_rows(Some("/one")).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].snapshot.as_deref(), Some("current"));
    assert_eq!(rows[0].revision, 1);
    assert_eq!(rows[0].checked_at, 10);
    assert!(store.github_rows(Some("/three")).unwrap().is_empty());
}

#[test]
fn a_late_repository_lookup_cannot_overwrite_a_newer_mapping() {
    let store = FlockStore::open_in_memory().unwrap();
    store
        .github_map_if_current("/one", "org/first", 7, None)
        .unwrap();
    let old = store.github_mapping("/one").unwrap();
    store
        .github_map_if_current("/one", "org/new", 8, old.as_ref())
        .unwrap();
    assert!(
        !store
            .github_map_if_current("/one", "org/old", 9, old.as_ref())
            .unwrap()
    );
    assert_eq!(
        store.github_mapping("/one").unwrap(),
        Some(("org/new".into(), 8))
    );
}

#[test]
fn recovery_scan_cannot_preempt_a_new_window_or_a_changed_mapping() {
    let home = tempfile::tempdir().unwrap();
    let hub = FlockStore::open(home.path()).unwrap();
    let window = FlockStore::open(home.path()).unwrap();
    hub.github_map_if_current("/one", "org/repo", 7, None)
        .unwrap();
    for number in [44, 45] {
        let ticket = hub.github_begin("/one", 7, number).unwrap();
        hub.github_finish(&ticket, Ok("old"), 10).unwrap();
    }
    let scan = hub.github_rows(Some("/one")).unwrap();
    let ticket = window.github_begin("/one", 7, 44).unwrap();
    assert!(hub.github_begin_recovery(&scan[0]).unwrap().is_none());
    assert!(window.github_finish(&ticket, Ok("new"), 10).unwrap());
    assert!(hub.github_begin_recovery(&scan[0]).unwrap().is_none());
    let mapping = window.github_mapping("/one").unwrap();
    window
        .github_map_if_current("/one", "org/new", 8, mapping.as_ref())
        .unwrap();
    assert!(hub.github_begin_recovery(&scan[1]).unwrap().is_none());
}

#[test]
fn queue_claims_are_durable_and_bound_to_the_mapping_and_revision() {
    let home = tempfile::tempdir().unwrap();
    let a = FlockStore::open(home.path()).unwrap();
    let b = FlockStore::open(home.path()).unwrap();
    a.github_map_if_current("/site", "org/repo", 7, None)
        .unwrap();
    let ticket = a.github_begin("/site", 7, 44).unwrap();
    assert!(a.github_finish(&ticket, Ok("evidence"), 10).unwrap());
    let save = |store: &FlockStore, version, revision| {
        store
            .github_save_queue(
                "/site",
                "org/repo",
                7,
                version,
                "pending",
                Some((44, revision)),
            )
            .unwrap()
    };
    assert!(save(&a, 0, 1));
    assert!(!save(&b, 0, 1));
    let ticket = b.github_begin("/site", 7, 44).unwrap();
    assert!(!save(&a, 1, 1));
    assert!(b.github_finish(&ticket, Ok("new"), 20).unwrap());
    assert!(!save(&a, 1, 1));
    assert!(
        b.github_map_if_current("/site", "org/other", 8, Some(&("org/repo".into(), 7)))
            .unwrap()
    );
    assert!(!save(&a, 1, 2));
    drop((a, b));
    let store = FlockStore::open(home.path()).unwrap();
    assert_eq!(store.github_queue(7).unwrap(), Some((1, "pending".into())));
}

#[test]
fn first_queue_poll_does_not_supersede_a_foreground_ticket_or_a_new_mapping() {
    let store = FlockStore::open_in_memory().unwrap();
    store
        .github_map_if_current("/one", "org/repo", 7, None)
        .unwrap();
    let foreground = store.github_begin("/one", 7, 42).unwrap();
    assert!(store.github_begin_queued("/one", 7, 42).unwrap().is_none());
    assert!(store.github_finish(&foreground, Ok("fresh"), 100).unwrap());
    let poll = store.github_begin_queued("/one", 7, 43).unwrap().unwrap();
    assert!(store.github_finish(&poll, Ok("queued"), 100).unwrap());
    let old = store.github_mapping("/one").unwrap();
    store
        .github_map_if_current("/one", "org/new", 8, old.as_ref())
        .unwrap();
    assert!(store.github_begin_queued("/one", 7, 44).unwrap().is_none());
}
