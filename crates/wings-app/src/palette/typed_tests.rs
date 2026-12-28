use super::*;

#[test]
fn old_names_lead_to_the_new_place() {
    let now = |q| old_name(q).map(|o| o.now);
    assert_eq!(now("sessions"), Some("Chats"));
    assert_eq!(now(" Cron  Jobs "), Some("Routines"));
    assert_eq!(now("gate"), Some("Machines"));
    assert_eq!(now("art"), Some("Library"));
    assert_eq!(now("pro"), Some("Agents"));
    assert_eq!(now("pr"), None, "too short to single out a word");
    assert_eq!(now("chats"), None);
    for old in &OLD_NAMES {
        assert!(parse(old.what).is_some(), "nothing runs {}", old.what);
    }
}

#[test]
fn only_whole_paths_are_folders() {
    for path in ["/work/garden", "C:\\work", "d:/work"] {
        assert!(is_folder_path(path), "{path}");
    }
    for text in ["/", "~/work", "work/garden", "C:", "a: b"] {
        assert!(!is_folder_path(text), "{text}");
    }
}
