use std::collections::BTreeMap;
use std::path::Path;

use super::{
    ExistingHandler, HandlerOwnership, OWNER_MARKER_DATA, OWNER_MARKER_VALUE,
    PROTOCOL_COMMAND_SUBKEY, PROTOCOL_DISPLAY_NAME, PROTOCOL_ICON_SUBKEY, PROTOCOL_REG_SUBKEY,
    ProtocolRegError, ProtocolRegOutcome, ProtocolUnregOutcome, RegistryBackend, RegistryValue,
    URL_PROTOCOL_VALUE, classify_existing, decode_reg_utf16le, encode_utf16le_bytes,
    extract_command_exe, format_command_line, format_icon_location, register_with, unregister_with,
    validate_exe_path,
};

#[derive(Default)]
struct FakeRegistry {
    key_exists: bool,
    values: BTreeMap<(String, String), RegistryValue>,
    writes: usize,
    deletes: usize,
    fail_read: Option<ProtocolRegError>,
    fail_write: Option<ProtocolRegError>,
    fail_delete: Option<ProtocolRegError>,
}

impl FakeRegistry {
    fn with_handler(registered_by: RegistryValue, command: RegistryValue) -> Self {
        let mut reg = Self {
            key_exists: true,
            ..Self::default()
        };
        if !matches!(registered_by, RegistryValue::Missing) {
            reg.values.insert(
                (
                    PROTOCOL_REG_SUBKEY.to_owned(),
                    OWNER_MARKER_VALUE.to_owned(),
                ),
                registered_by,
            );
        }
        if !matches!(command, RegistryValue::Missing) {
            reg.values
                .insert((PROTOCOL_COMMAND_SUBKEY.to_owned(), String::new()), command);
        }
        reg
    }

    fn get(&self, subkey: &str, name: &str) -> Option<&RegistryValue> {
        self.values.get(&(subkey.to_owned(), name.to_owned()))
    }
}

impl RegistryBackend for FakeRegistry {
    fn read_existing(&self) -> Result<Option<ExistingHandler>, ProtocolRegError> {
        if let Some(err) = &self.fail_read {
            return Err(err.clone());
        }
        if !self.key_exists {
            return Ok(None);
        }
        let registered_by = self
            .get(PROTOCOL_REG_SUBKEY, OWNER_MARKER_VALUE)
            .cloned()
            .unwrap_or(RegistryValue::Missing);
        let command = self
            .get(PROTOCOL_COMMAND_SUBKEY, "")
            .cloned()
            .unwrap_or(RegistryValue::Missing);
        Ok(Some(ExistingHandler {
            registered_by,
            command,
        }))
    }

    fn write_entries(&mut self, validated_exe: &str) -> Result<(), ProtocolRegError> {
        if let Some(err) = &self.fail_write {
            return Err(err.clone());
        }
        self.key_exists = true;
        self.writes += 1;
        self.values.insert(
            (PROTOCOL_REG_SUBKEY.to_owned(), String::new()),
            RegistryValue::String(PROTOCOL_DISPLAY_NAME.to_owned()),
        );
        self.values.insert(
            (
                PROTOCOL_REG_SUBKEY.to_owned(),
                URL_PROTOCOL_VALUE.to_owned(),
            ),
            RegistryValue::String(String::new()),
        );
        self.values.insert(
            (
                PROTOCOL_REG_SUBKEY.to_owned(),
                OWNER_MARKER_VALUE.to_owned(),
            ),
            RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
        );
        self.values.insert(
            (PROTOCOL_ICON_SUBKEY.to_owned(), String::new()),
            RegistryValue::String(format_icon_location(validated_exe)),
        );
        self.values.insert(
            (PROTOCOL_COMMAND_SUBKEY.to_owned(), String::new()),
            RegistryValue::String(format_command_line(validated_exe)),
        );
        Ok(())
    }

    fn delete_tree(&mut self) -> Result<(), ProtocolRegError> {
        if let Some(err) = &self.fail_delete {
            return Err(err.clone());
        }
        self.key_exists = false;
        self.values.clear();
        self.deletes += 1;
        Ok(())
    }
}

#[test]
fn validate_exe_path_accepts_valid_and_unwraps_strict_verbatim_drive() {
    assert_eq!(
        validate_exe_path(r"C:\Program Files\Hermes Wings\hermes-wings.exe").as_deref(),
        Ok(r"C:\Program Files\Hermes Wings\hermes-wings.exe")
    );
    assert_eq!(
        validate_exe_path("d:/Apps/Wings/hermes-wings.exe").as_deref(),
        Ok(r"d:\Apps\Wings\hermes-wings.exe")
    );
    assert_eq!(
        validate_exe_path(r"C:\Apps\.\Wings\\hermes-wings.exe").as_deref(),
        Ok(r"C:\Apps\Wings\hermes-wings.exe")
    );
    assert_eq!(
        validate_exe_path(r"\\?\C:\Program Files\Hermes Wings\hermes-wings.exe").as_deref(),
        Ok(r"C:\Program Files\Hermes Wings\hermes-wings.exe")
    );
    assert_eq!(
        validate_exe_path(r"\\?\c:\日本語\café\hermes-wings.exe").as_deref(),
        Ok(r"c:\日本語\café\hermes-wings.exe")
    );
}

#[test]
fn validate_exe_path_rejects_quotes_controls_and_verbatim_quirks() {
    let invalid = [
        "",
        "   ",
        r" C:\Apps\hermes-wings.exe",
        r"C:\Apps\hermes-wings.exe ",
        r#"C:\Apps\"evil"\hermes-wings.exe"#,
        "C:\\Apps\\\0\\hermes-wings.exe",
        "C:\\Apps\\\n\\hermes-wings.exe",
        "C:\\Apps\\\r\\hermes-wings.exe",
        "C:\\Apps\\\t\\hermes-wings.exe",
        "C:\\Apps\\\x1f\\hermes-wings.exe",
        "C:\\Apps\\\x7f\\hermes-wings.exe",
        "C:\\Apps\\\u{0085}\\hermes-wings.exe",
        "hermes-wings.exe",
        r"relative\hermes-wings.exe",
        r"C:relative\hermes-wings.exe",
        "/usr/local/bin/hermes-wings",
        r"C:\",
        r"C:\Apps\",
        r"C:\Apps/.",
        r"C:\Apps\..\hermes-wings.exe",
        r"C:\Apps\hermes-wings.exe:ads",
        r"C:\Apps\hermes-*.exe",
        r"C:\Apps\hermes-?.exe",
        r"\\server\share\hermes-wings.exe",
        "//server/share/hermes-wings.exe",
        r"\/server/share/hermes-wings.exe",
        r"/\server\share\hermes-wings.exe",
        r"\\.\C:\Apps\hermes-wings.exe",
        r"\\.\COM1",
        r"//?/C:\Apps\hermes-wings.exe",
        r"//./C:\Apps\hermes-wings.exe",
        r"\\?\UNC\server\share\hermes-wings.exe",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\hermes-wings.exe",
        r"\\?\Volume{01234567}\hermes-wings.exe",
        r"\\?\C:",
        r"\\?\C:\",
        r"\\?\C:rel\hermes-wings.exe",
        r"\\?\C:/Apps/hermes-wings.exe",
        r"\\?\1:\Apps\hermes-wings.exe",
        r"\\?\C:\\Apps\hermes-wings.exe",
        r"\\?\C:\Apps\.\hermes-wings.exe",
        r"\\?\C:\Apps\..\hermes-wings.exe",
        r"\\?\C:\Apps/hermes-wings.exe",
    ];
    for candidate in invalid {
        assert!(
            matches!(
                validate_exe_path(candidate),
                Err(ProtocolRegError::InvalidExePath(_))
            ),
            "expected InvalidExePath for {candidate:?}"
        );
    }

    let too_long = format!(r"C:\{}\hermes-wings.exe", "a".repeat(32_760));
    assert!(matches!(
        validate_exe_path(&too_long),
        Err(ProtocolRegError::InvalidExePath(_))
    ));
}

#[test]
fn formatting_matches_windows_installer_and_scripts_verbatim() {
    let exe = r"C:\Program Files\Hermes Wings\hermes-wings.exe";
    assert_eq!(PROTOCOL_REG_SUBKEY, r"Software\Classes\hermes");
    assert_eq!(PROTOCOL_ICON_SUBKEY, r"Software\Classes\hermes\DefaultIcon");
    assert_eq!(
        PROTOCOL_COMMAND_SUBKEY,
        r"Software\Classes\hermes\shell\open\command"
    );
    assert_eq!(PROTOCOL_DISPLAY_NAME, "URL:Hermes Wings Protocol");
    assert_eq!(URL_PROTOCOL_VALUE, "URL Protocol");
    assert_eq!(OWNER_MARKER_VALUE, "RegisteredBy");
    assert_eq!(OWNER_MARKER_DATA, "HermesWings");
    assert_eq!(
        format_icon_location(exe),
        r#""C:\Program Files\Hermes Wings\hermes-wings.exe",0"#
    );
    assert_eq!(
        format_command_line(exe),
        r#""C:\Program Files\Hermes Wings\hermes-wings.exe" "%1""#
    );
}

#[test]
fn extract_command_exe_parses_quoted_and_unquoted_commands() {
    assert_eq!(
        extract_command_exe(r#""C:\Program Files\Hermes Wings\hermes-wings.exe" "%1""#),
        Some(r"C:\Program Files\Hermes Wings\hermes-wings.exe")
    );
    assert_eq!(
        extract_command_exe(r#"  "C:\Apps\hermes-wings.exe"  "#),
        Some(r"C:\Apps\hermes-wings.exe")
    );
    assert_eq!(
        extract_command_exe(r#"C:\Apps\hermes-wings.exe "%1""#),
        Some(r"C:\Apps\hermes-wings.exe")
    );
    assert_eq!(
        extract_command_exe(r"C:\Apps\hermes-wings.exe"),
        Some(r"C:\Apps\hermes-wings.exe")
    );
    assert_eq!(extract_command_exe(""), None);
    assert_eq!(extract_command_exe("   "), None);
    assert_eq!(extract_command_exe(r#""" "%1""#), None);
    assert_eq!(extract_command_exe(r#""C:\Apps\unclosed"#), None);
}

#[test]
fn register_creates_all_expected_entries_and_is_idempotent() {
    let mut reg = FakeRegistry::default();
    let exe = Path::new(r"\\?\C:\Apps\Hermes Wings\hermes-wings.exe");
    let expected_cmd = r#""C:\Apps\Hermes Wings\hermes-wings.exe" "%1""#;
    let expected_icon = r#""C:\Apps\Hermes Wings\hermes-wings.exe",0"#;

    let first = register_with(&mut reg, exe, false).expect("fresh register");
    assert_eq!(
        first,
        ProtocolRegOutcome::Registered {
            command: expected_cmd.to_owned(),
        }
    );
    assert_eq!(
        reg.get(PROTOCOL_REG_SUBKEY, ""),
        Some(&RegistryValue::String(PROTOCOL_DISPLAY_NAME.to_owned()))
    );
    assert_eq!(
        reg.get(PROTOCOL_REG_SUBKEY, URL_PROTOCOL_VALUE),
        Some(&RegistryValue::String(String::new()))
    );
    assert_eq!(
        reg.get(PROTOCOL_REG_SUBKEY, OWNER_MARKER_VALUE),
        Some(&RegistryValue::String(OWNER_MARKER_DATA.to_owned()))
    );
    assert_eq!(
        reg.get(PROTOCOL_ICON_SUBKEY, ""),
        Some(&RegistryValue::String(expected_icon.to_owned()))
    );
    assert_eq!(
        reg.get(PROTOCOL_COMMAND_SUBKEY, ""),
        Some(&RegistryValue::String(expected_cmd.to_owned()))
    );

    let second = register_with(
        &mut reg,
        Path::new(r"c:\apps\hermes wings\HERMES-WINGS.EXE"),
        false,
    )
    .expect("case-insensitive re-register");
    assert_eq!(
        second,
        ProtocolRegOutcome::Updated {
            command: r#""c:\apps\hermes wings\HERMES-WINGS.EXE" "%1""#.to_owned(),
            forced: false,
        }
    );
    assert_eq!(reg.writes, 2);
}

#[test]
fn register_refuses_other_app_without_force_and_replaces_with_force() {
    let exe = Path::new(r"C:\Apps\Wings\hermes-wings.exe");
    let desktop_cmd = r#""C:\Apps\Hermes Desktop\Hermes.exe" "%1""#;

    let cases = [
        // Missing owner marker pointing at Hermes Desktop.
        (
            RegistryValue::Missing,
            RegistryValue::String(desktop_cmd.to_owned()),
            Some(desktop_cmd.to_owned()),
        ),
        // Stale HermesWings marker after Hermes Desktop overwrote shell\open\command.
        (
            RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
            RegistryValue::String(desktop_cmd.to_owned()),
            Some(desktop_cmd.to_owned()),
        ),
        // Foreign owner marker even when command points to the same path.
        (
            RegistryValue::String("OtherApp".to_owned()),
            RegistryValue::String(r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned()),
            Some(r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned()),
        ),
        // Non-string owner marker.
        (
            RegistryValue::Other,
            RegistryValue::String(r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned()),
            Some(r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned()),
        ),
        // Bare existing key with no marker and no command.
        (RegistryValue::Missing, RegistryValue::Missing, None),
        // Missing marker pointing at a different wings.iss install path.
        (
            RegistryValue::Missing,
            RegistryValue::String(
                r#""C:\Program Files\Hermes Wings\hermes-wings.exe" "%1""#.to_owned(),
            ),
            Some(r#""C:\Program Files\Hermes Wings\hermes-wings.exe" "%1""#.to_owned()),
        ),
        // Non-string command value with matching marker.
        (
            RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
            RegistryValue::Other,
            Some("<non-string registry value>".to_owned()),
        ),
    ];

    for (marker, cmd, expected_display) in cases {
        let mut reg = FakeRegistry::with_handler(marker, cmd);
        let err = register_with(&mut reg, exe, false).expect_err("must refuse without --force");
        assert_eq!(err, ProtocolRegError::OwnedByOther(expected_display));
        assert_eq!(reg.writes, 0, "refused register must not mutate registry");

        let forced = register_with(&mut reg, exe, true).expect("must replace with --force");
        assert_eq!(
            forced,
            ProtocolRegOutcome::Updated {
                command: r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned(),
                forced: true,
            }
        );
        assert_eq!(reg.writes, 1);
        assert_eq!(
            reg.get(PROTOCOL_REG_SUBKEY, OWNER_MARKER_VALUE),
            Some(&RegistryValue::String(OWNER_MARKER_DATA.to_owned()))
        );
    }
}

#[test]
fn register_updates_legacy_same_exe_and_other_marked_wings_copy() {
    let exe = Path::new(r"C:\Apps\Wings\hermes-wings.exe");

    // Legacy registration written by wings.iss / win-build-wings.ps1 (no RegisteredBy).
    let mut legacy = FakeRegistry::with_handler(
        RegistryValue::Missing,
        RegistryValue::String(r#""c:\apps\wings\hermes-wings.exe" "%1""#.to_owned()),
    );
    let res = register_with(&mut legacy, exe, false).expect("upgrade legacy same exe");
    assert_eq!(
        res,
        ProtocolRegOutcome::Updated {
            command: r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned(),
            forced: false,
        }
    );
    assert_eq!(
        legacy.get(PROTOCOL_REG_SUBKEY, OWNER_MARKER_VALUE),
        Some(&RegistryValue::String(OWNER_MARKER_DATA.to_owned()))
    );

    // Another portable Wings copy with matching HermesWings marker.
    let mut other_wings = FakeRegistry::with_handler(
        RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
        RegistryValue::String(r#""C:\Apps\Wings-Old\hermes-wings.exe" "%1""#.to_owned()),
    );
    let moved = register_with(&mut other_wings, exe, false).expect("update marked Wings copy");
    assert_eq!(
        moved,
        ProtocolRegOutcome::Updated {
            command: r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned(),
            forced: false,
        }
    );

    // Incomplete prior write with matching HermesWings marker and absent command.
    let mut incomplete = FakeRegistry::with_handler(
        RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
        RegistryValue::Missing,
    );
    let repaired = register_with(&mut incomplete, exe, false).expect("repair incomplete key");
    assert_eq!(
        repaired,
        ProtocolRegOutcome::Updated {
            command: r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned(),
            forced: false,
        }
    );
}

#[test]
fn unregister_removes_only_matching_exe_and_protects_other_handlers() {
    let exe = Path::new(r"C:\Apps\Wings\hermes-wings.exe");

    let mut empty = FakeRegistry::default();
    assert_eq!(
        unregister_with(&mut empty, exe),
        Ok(ProtocolUnregOutcome::NotRegistered)
    );
    assert_eq!(empty.deletes, 0);

    // Owned with matching marker.
    let mut owned = FakeRegistry::with_handler(
        RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
        RegistryValue::String(r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned()),
    );
    assert_eq!(
        unregister_with(&mut owned, exe),
        Ok(ProtocolUnregOutcome::Unregistered)
    );
    assert!(!owned.key_exists);
    assert_eq!(owned.deletes, 1);

    // Legacy unmarked registration pointing to this exact exe (case-insensitive).
    let mut legacy = FakeRegistry::with_handler(
        RegistryValue::Missing,
        RegistryValue::String(r#""c:/apps/wings/HERMES-WINGS.EXE" "%1""#.to_owned()),
    );
    assert_eq!(
        unregister_with(&mut legacy, exe),
        Ok(ProtocolUnregOutcome::Unregistered)
    );
    assert!(!legacy.key_exists);

    // Refused cases: Hermes Desktop, stale marker, different Wings copy, foreign marker, incomplete.
    for (marker, cmd) in [
        (
            RegistryValue::Missing,
            RegistryValue::String(r#""C:\Apps\Hermes Desktop\Hermes.exe" "%1""#.to_owned()),
        ),
        (
            RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
            RegistryValue::String(r#""C:\Apps\Hermes Desktop\Hermes.exe" "%1""#.to_owned()),
        ),
        (
            RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
            RegistryValue::String(r#""C:\Apps\Wings-Other\hermes-wings.exe" "%1""#.to_owned()),
        ),
        (
            RegistryValue::String("OtherApp".to_owned()),
            RegistryValue::String(r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned()),
        ),
        (
            RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
            RegistryValue::Missing,
        ),
        (RegistryValue::Missing, RegistryValue::Missing),
        (
            RegistryValue::Missing,
            RegistryValue::String(r#""%LOCALAPPDATA%\Hermes\Hermes.exe" "%1""#.to_owned()),
        ),
    ] {
        let mut protected = FakeRegistry::with_handler(marker, cmd);
        assert!(
            matches!(
                unregister_with(&mut protected, exe),
                Err(ProtocolRegError::OwnedByOther(_))
            ),
            "expected OwnedByOther on unregister"
        );
        assert!(protected.key_exists);
        assert_eq!(protected.deletes, 0);
    }

    assert_eq!(
        classify_existing(
            &ExistingHandler {
                registered_by: RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
                command: RegistryValue::String(
                    r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned()
                ),
            },
            r"C:\Apps\Wings\hermes-wings.exe",
        ),
        HandlerOwnership::ThisExe
    );
}

#[test]
fn utf16le_helpers_round_trip_and_reject_malformed_bytes() {
    let wide: Vec<u16> = "Hermes café🚀".encode_utf16().chain(Some(0)).collect();
    let bytes = encode_utf16le_bytes(&wide);
    assert_eq!(bytes.len(), wide.len() * 2);
    assert_eq!(bytes[bytes.len() - 2..], [0, 0]);
    assert_eq!(decode_reg_utf16le(&bytes).as_deref(), Some("Hermes café🚀"));

    // Empty REG_SZ with single trailing NUL.
    assert_eq!(encode_utf16le_bytes(&[0]), vec![0, 0]);
    assert_eq!(decode_reg_utf16le(&[0, 0]).as_deref(), Some(""));
    assert_eq!(decode_reg_utf16le(&[]).as_deref(), Some(""));

    // Stops at embedded NUL (Win32 string semantics).
    assert_eq!(decode_reg_utf16le(b"a\0\0\0b\0\0\0").as_deref(), Some("a"));

    // Odd byte length or lone UTF-16 surrogate returns None.
    assert_eq!(decode_reg_utf16le(&[b'a', 0, b'b']), None);
    assert_eq!(decode_reg_utf16le(&0xD800u16.to_le_bytes()), None);
}

#[test]
fn backend_errors_and_invalid_paths_propagate_without_mutation() {
    let io_err = ProtocolRegError::Registry {
        operation: "RegOpenKeyExW",
        subkey: PROTOCOL_REG_SUBKEY.to_owned(),
        code: 5,
    };
    let mut reg = FakeRegistry {
        fail_read: Some(io_err.clone()),
        ..FakeRegistry::default()
    };
    let exe = Path::new(r"C:\Apps\Wings\hermes-wings.exe");
    assert_eq!(register_with(&mut reg, exe, true), Err(io_err.clone()));
    assert_eq!(unregister_with(&mut reg, exe), Err(io_err));
    assert_eq!(reg.writes, 0);
    assert_eq!(reg.deletes, 0);

    let write_err = ProtocolRegError::Registry {
        operation: "RegSetValueExW",
        subkey: PROTOCOL_COMMAND_SUBKEY.to_owned(),
        code: 5,
    };
    let mut reg_w = FakeRegistry {
        fail_write: Some(write_err.clone()),
        ..FakeRegistry::default()
    };
    assert_eq!(register_with(&mut reg_w, exe, false), Err(write_err));

    let del_err = ProtocolRegError::Registry {
        operation: "RegDeleteTreeW",
        subkey: PROTOCOL_REG_SUBKEY.to_owned(),
        code: 5,
    };
    let mut reg_d = FakeRegistry::with_handler(
        RegistryValue::String(OWNER_MARKER_DATA.to_owned()),
        RegistryValue::String(r#""C:\Apps\Wings\hermes-wings.exe" "%1""#.to_owned()),
    );
    reg_d.fail_delete = Some(del_err.clone());
    assert_eq!(unregister_with(&mut reg_d, exe), Err(del_err));

    let mut clean = FakeRegistry::default();
    assert!(matches!(
        register_with(&mut clean, Path::new(r#"C:\bad"path\a.exe"#), true),
        Err(ProtocolRegError::InvalidExePath(_))
    ));
    assert!(matches!(
        unregister_with(&mut clean, Path::new(r"\\?\GLOBALROOT\x")),
        Err(ProtocolRegError::InvalidExePath(_))
    ));
}

#[cfg(not(any(windows, target_os = "linux")))]
#[test]
fn non_windows_entrypoints_return_unsupported_platform() {
    use super::{
        register_protocol, register_protocol_for_current_exe, unregister_protocol,
        unregister_protocol_for_current_exe,
    };
    let exe = Path::new("/usr/local/bin/hermes-wings");
    assert_eq!(
        register_protocol(exe, false),
        Err(ProtocolRegError::UnsupportedPlatform)
    );
    assert_eq!(
        register_protocol_for_current_exe(true),
        Err(ProtocolRegError::UnsupportedPlatform)
    );
    assert_eq!(
        unregister_protocol(exe),
        Err(ProtocolRegError::UnsupportedPlatform)
    );
    assert_eq!(
        unregister_protocol_for_current_exe(),
        Err(ProtocolRegError::UnsupportedPlatform)
    );
    assert!(
        ProtocolRegError::UnsupportedPlatform
            .to_string()
            .contains("Windows")
    );
}

#[cfg(windows)]
#[test]
fn windows_entrypoints_reject_invalid_path_before_touching_registry() {
    use super::{register_protocol, unregister_protocol};
    assert!(matches!(
        register_protocol(Path::new(r#"C:\invalid"exe.exe"#), false),
        Err(ProtocolRegError::InvalidExePath(_))
    ));
    assert!(matches!(
        unregister_protocol(Path::new(r"\\?\UNC\server\share\a.exe")),
        Err(ProtocolRegError::InvalidExePath(_))
    ));
}
