//! Commit, cleanup and a later manual replacement are separate events.
use super::*;

fn transaction(name: &str, run: impl FnOnce(&Layout, &str)) {
    crate::install_test_guards();
    let home = env::temp_dir().join(format!("cleanup {} {name}", std::process::id()));
    fs::create_dir(&home).unwrap();
    let layout = Layout::at(home.join("cache"), home.join("Wings Ü")).unwrap();
    layout.check_destination().unwrap();
    for (folder, version) in [
        (layout.previous(), "oldest"),
        (layout.app.clone(), "old"),
        (layout.staged(), "new"),
    ] {
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("item"), version).unwrap();
    }
    let seal = bundle_digest(&layout.staged()).unwrap();
    run(&layout, &seal);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn cleanup_cannot_turn_a_live_launch_into_a_failed_update() {
    transaction("cleanup", |layout, seal| {
        layout
            .swap(seal, || fs::create_dir(layout.root.join("fail-disarm")))
            .unwrap();
        assert_eq!(fs::read_to_string(layout.app.join("item")).unwrap(), "new");
        assert!(!layout.root.join("error.txt").exists());
        assert!(layout.pending());
        fs::remove_dir(layout.root.join("fail-disarm")).unwrap();
        fs::write(layout.app.join("after-start.log"), b"ok").unwrap();
        let (_, receipt) = Layout::from_record(&layout.root).unwrap();
        assert_eq!(receipt["phase"], "committed");
        layout.recover(&receipt).unwrap();
        assert!(layout.app.join("after-start.log").exists());
        assert!(!layout.pending());
    });
}

#[test]
fn full_disk_at_commit_cannot_launch_a_second_copy() {
    transaction("full", |layout, seal| {
        layout
            .swap(seal, || {
                fs::create_dir(layout.root.join("transaction.next"))
            })
            .unwrap();
        assert_eq!(fs::read_to_string(layout.app.join("item")).unwrap(), "new");
        assert!(!layout.pending());
    });
}

#[test]
fn failure_before_prepared_keeps_the_installed_version() {
    transaction("early", |layout, seal| {
        let original = bundle_digest(&layout.app).unwrap();
        fs::create_dir(layout.root.join("transaction.next")).unwrap();
        assert!(layout.swap(seal, || panic!("must not launch")).is_err());
        assert_eq!(bundle_digest(&layout.app).unwrap(), original);
        assert!(!layout.pending());
    });
}

#[test]
fn interrupted_check_cannot_replace_a_later_manual_install() {
    for phase in ["committed", "checking"] {
        transaction(phase, |layout, seal| {
            let old = bundle_digest(&layout.app).unwrap();
            fs::remove_dir_all(layout.previous()).unwrap();
            fs::rename(&layout.app, layout.previous()).unwrap();
            fs::rename(layout.staged(), &layout.app).unwrap();
            let id = wings_platform::file_identity(&layout.app).unwrap();
            let receipt =
                json!({"phase":phase,"old":old,"seal":seal,"candidate":[id.volume,id.index]});
            fs::write(layout.root.join("transaction.json"), receipt.to_string()).unwrap();
            let manual = layout.root.join("manual");
            fs::create_dir(&manual).unwrap();
            fs::write(manual.join("item"), "manual").unwrap();
            fs::rename(&layout.app, layout.staged()).unwrap();
            fs::rename(manual, &layout.app).unwrap();
            layout.recover(&receipt).unwrap();
            assert_eq!(
                fs::read_to_string(layout.app.join("item")).unwrap(),
                "manual",
                "{phase}"
            );
            assert!(!layout.pending());
            assert!(!layout.root.join("error.txt").exists());
        });
    }
}

#[test]
fn stale_recovery_stays_silent_without_launching_wings() {
    for (case, expect_launch, expect_item, expect_error) in [
        ("missing", false, "old", false),
        ("committed", false, "new", false),
        ("manual", false, "manual", false),
        ("prepared", true, "old", true),
        ("checking", true, "old", true),
    ] {
        transaction(&format!("silent-{case}"), |layout, seal| {
            let old = bundle_digest(&layout.app).unwrap();
            let id = wings_platform::file_identity(&layout.staged()).unwrap();
            let write_receipt = |phase: &str| {
                let v = json!({
                    "app": layout.app,
                    "backup": layout.previous(),
                    "stage": layout.staged(),
                    "old": old,
                    "seal": seal,
                    "phase": phase,
                    "candidate": [id.volume, id.index],
                });
                fs::write(layout.root.join("transaction.json"), v.to_string()).unwrap();
            };
            match case {
                "missing" => {}
                "committed" | "checking" => {
                    fs::remove_dir_all(layout.previous()).unwrap();
                    fs::rename(&layout.app, layout.previous()).unwrap();
                    fs::rename(layout.staged(), &layout.app).unwrap();
                    write_receipt(case);
                }
                "manual" => {
                    fs::remove_dir_all(layout.previous()).unwrap();
                    fs::rename(&layout.app, layout.previous()).unwrap();
                    let manual = layout.root.join("manual");
                    fs::create_dir(&manual).unwrap();
                    fs::write(manual.join("item"), "manual").unwrap();
                    fs::rename(manual, &layout.app).unwrap();
                    write_receipt("checking");
                }
                "prepared" => write_receipt("prepared"),
                _ => unreachable!(),
            }
            let gate = lockfile(&layout.root, "running").unwrap();
            let mut launched = false;
            handoff::recover_and_launch(&layout.root, gate, |_| {
                launched = true;
                Ok(())
            })
            .unwrap();
            assert_eq!(launched, expect_launch, "{case}");
            assert_eq!(
                fs::read_to_string(layout.app.join("item")).unwrap(),
                expect_item,
                "{case}"
            );
            assert_eq!(
                layout.root.join("error.txt").exists(),
                expect_error,
                "{case}"
            );
            assert!(!layout.pending(), "{case}");
        });
    }
}
