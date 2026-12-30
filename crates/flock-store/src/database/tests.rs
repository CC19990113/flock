use super::*;
use tempfile::tempdir;

#[test]
fn new_install_uses_private_user_directory_but_never_displaces_home_data() {
    let disk = tempdir().unwrap();
    let install = disk.path().join("D 盘").join("Flock").join("data");
    for user in ["one", "two"] {
        let profile = tempdir().unwrap();
        let home = profile.path();
        let private = install.join(user);
        fs::create_dir_all(&private).unwrap();
        let select = || Ok(Some(private.clone()));
        assert_eq!(
            select_initial(home, false, select).unwrap().path,
            private.join("flock.db")
        );
        assert_eq!(
            select_initial(home, true, select).unwrap().path,
            home.join("flock.db")
        );
        fs::write(home.join("flock.db"), "legacy").unwrap();
        assert_eq!(
            select_initial(home, false, || panic!("legacy database wins"))
                .unwrap()
                .path,
            home.join("flock.db")
        );
    }
}

#[test]
fn unavailable_install_directory_records_first_boot_fallback() {
    let profile = tempdir().unwrap();
    let home = profile.path();
    let state = select_initial(home, false, || {
        Err(FlockError::Storage("access denied".into()))
    })
    .unwrap();
    assert_eq!(state.path, home.join("flock.db"));
    assert!(state.fallback_reason.unwrap().contains("access denied"));
    let private = home.join("read only");
    fs::create_dir(&private).unwrap();
    let mut perms = private.metadata().unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&private, perms).unwrap();
    let state = select_initial(home, false, || Ok(Some(private))).unwrap();
    assert_eq!(state.path, home.join("flock.db"));
    assert!(state.fallback_reason.is_some());
}
