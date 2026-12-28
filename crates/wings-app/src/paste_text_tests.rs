use gpui::{
    ClipboardItem, Focusable, Keystroke, OperatingSystem, TestAppContext, VisualTestContext,
    WindowHandle,
};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::core::{Attachment, Client, Phase, SessionExtras};

use super::label;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

struct Rig {
    win: WindowHandle<WingsWorkspace>,
    vcx: VisualTestContext,
    os: OperatingSystem,
}

impl Rig {
    fn new(source: &str, phase: Phase, cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = phase;
        client.tabs[0].chat.id = "sess-1".into();
        let extras = SessionExtras {
            source: source.into(),
            ..Default::default()
        };
        client.session_extras.insert("sess-1".into(), extras);
        let os = cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            crate::bootstrap::install_app_menus(cx);
            cx.set_global(Pcg(client));
            cx.platform_info().os
        });
        let win = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
            ws.gateway_url = Some("https://gateway.example.test".into());
            ws.connection_mode = ConnectionMode::Connected;
            ws.project_client_now(cx);
            let focus = ws.composer_input.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
            ws
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();
        Self { win, vcx, os }
    }

    /// Pastes `text`; the message box, and how many files are attached or being read.
    fn paste(&mut self, text: &str) -> (String, usize) {
        self.vcx
            .write_to_clipboard(ClipboardItem::new_string(text.into()));
        let keys = Keystroke::parse_with_os("secondary-v", self.os).unwrap();
        self.vcx.dispatch_keystroke(self.win.into(), keys);
        self.vcx.run_until_parked();
        let text = self.win.read_with(&self.vcx, |ws, cx| {
            ws.composer_input.read(cx).text().to_owned()
        });
        let files = self.vcx.update(|_, cx| {
            let files = &cx.global::<Pcg>().0.tabs[0].files;
            files.items().len() + usize::from(files.reading())
        });
        (text.unwrap(), files)
    }
}

#[gpui::test]
fn only_a_paste_over_three_thousand_characters_becomes_a_file(cx: &mut TestAppContext) {
    let mut rig = Rig::new("desktop", Phase::Online, cx);
    let large = "é".repeat(3_001);
    assert_eq!(rig.paste(&large), (String::new(), 1));
    let stored = rig.vcx.update(|_, cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        while client.tabs[0].files.reading() {
            client.poll_files();
            std::thread::yield_now();
        }
        client.tabs[0].files.items()[0].bytes()
    });
    assert_eq!(stored, large.as_bytes());
    let mut rig = Rig::new("desktop", Phase::Online, cx);
    let fits = "é".repeat(3_000);
    assert_eq!(rig.paste(&format!("\n\n{fits}\n")), (fits, 0));
}

#[gpui::test]
fn a_large_paste_that_cannot_be_attached_is_inserted(cx: &mut TestAppContext) {
    let large = "a".repeat(3_001);
    for (source, phase) in [("telegram", Phase::Online), ("desktop", Phase::Lost)] {
        let mut rig = Rig::new(source, phase, cx);
        assert_eq!(rig.paste(&large), (large.clone(), 0), "{source}");
    }
}

#[gpui::test]
fn a_link_pasted_over_words_links_them(cx: &mut TestAppContext) {
    let mut rig = Rig::new("desktop", Phase::Online, cx);
    rig.paste("the [docs]");
    let select = |rig: &mut Rig| {
        let all = Keystroke::parse_with_os("secondary-a", rig.os).unwrap();
        rig.vcx.dispatch_keystroke(rig.win.into(), all);
    };
    select(&mut rig);
    let linked = r"[the \[docs\]](https://example.com/a)";
    assert_eq!(rig.paste("<https://example.com/a>").0, linked);
    // Prose that ends in a link's address still replaces.
    select(&mut rig);
    assert_eq!(
        rig.paste("see https://example.com").0,
        "see https://example.com"
    );
}

#[test]
fn a_pasted_file_reads_as_pasted_content() {
    let name = super::name();
    assert_eq!(label(&name, 900).as_deref(), Some("Pasted content (900 B)"));
    assert_eq!(
        label(&name, 3_072).as_deref(),
        Some("Pasted content (3.0 KB)")
    );
    assert_eq!(
        label(&name, 2 << 20).as_deref(),
        Some("Pasted content (2.0 MB)")
    );
    assert_eq!(label("pasted_content_my notes.txt", 9), None);
    assert_eq!(label("notes.txt", 9), None);
}

/// A 1x1 picture.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xe0\x12\x91k\0\0\x01%\0\xbd\xeeF9\x1e\0\0\0\0IEND\xaeB`\x82";

#[gpui::test]
fn a_click_on_an_attachment_shows_it(cx: &mut TestAppContext) {
    for (name, data) in [
        ("shot.png", PNG),
        ("notes.txt", b"first\nsecond".as_slice()),
    ] {
        let mut rig = Rig::new("desktop", Phase::Online, cx);
        rig.vcx
            .simulate_resize(gpui::size(gpui::px(1400.0), gpui::px(900.0)));
        rig.vcx.update(|_, cx| {
            let client = &mut cx.global_mut::<Pcg>().0;
            let (name, data) = (name.to_owned(), data.to_vec());
            let view = client.tabs[0].view_id;
            client.stage_files(view, vec![Attachment::Bytes { name, data }], || {});
            while client.tabs[0].files.reading() {
                client.poll_files();
                std::thread::yield_now();
            }
            assert_eq!(client.tabs[0].files.items().len(), 1);
        });
        rig.win
            .update(&mut rig.vcx, |ws, _, cx| {
                assert!(ws.sync_live_attachment_chips(cx));
                cx.notify();
            })
            .unwrap();
        for _ in 0..2 {
            let _ = rig.vcx.refresh();
            rig.vcx.run_until_parked();
        }
        let chip = rig.vcx.debug_bounds("composer-attachment-0").unwrap();
        rig.vcx
            .simulate_click(chip.center(), gpui::Modifiers::none());
        rig.vcx.run_until_parked();
        let large = rig.win.read_with(&rig.vcx, |ws, _| {
            let open = ws.image_lightbox.open.as_ref();
            assert!(ws.workspace.transcript.attachment_images.is_empty());
            open.map(|item| (item.label.clone(), item.dims))
        });
        let picture = name == "shot.png";
        let expected = picture.then(|| (name.to_owned(), Some((1, 1))));
        assert_eq!(large.unwrap(), expected);
        let panel = rig.vcx.debug_bounds("file-preview").is_some();
        assert_eq!(panel, !picture);

        // Another chat's Files does not show it.
        rig.vcx.update(|_, cx| cx.global_mut::<Pcg>().0.new_tab());
        let files = crate::right_panel::Tool::Files;
        for _ in 0..2 {
            rig.win
                .update(&mut rig.vcx, |ws, window, cx| {
                    ws.project_client_now(cx);
                    crate::right_panel::open(ws, files, window, cx);
                })
                .unwrap();
            rig.vcx.run_until_parked();
        }
        assert!(rig.vcx.debug_bounds("files-pane").is_some());
        assert!(rig.vcx.debug_bounds("file-preview").is_none());
    }
}
