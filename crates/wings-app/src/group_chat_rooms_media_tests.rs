use super::*;

#[gpui::test]
fn room_image_never_displays_a_hidden_chat_thumbnail_for_an_equal_key(cx: &mut TestAppContext) {
    use crate::globals::ProtocolClientGlobal as Pcg;
    use wings_protocol::core::RowMedia;
    use wings_transcript::model::{AttachmentImage, AttachmentImageFormat};

    let _live = Live::on();
    let url = "https://example.com/room.png";
    let events = json!([{
        "seq":7, "event_id":"e7", "room_id":"r1", "kind":"message.member",
        "actor":{"kind":"member", "member_id":"ada"},
        "payload":{"text":format!("![room](row-7-media-0)\n\n![served]({url})")}
    }]);
    let (win, mut vcx, _rx) = room(cx, json!({"running":true}), events);
    upd(win, &mut vcx, |ws, cx| {
        let tab = &mut cx.global_mut::<Pcg>().0.tabs[0];
        let idx = tab.chat.push("user", "photo".into());
        tab.chat.rows[idx].key = 7;
        tab.chat.rows[idx].media.push(RowMedia {
            kind: "image",
            src: "https://example.com/hidden.png".into(),
            alt: "photo".into(),
        });
        let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let bytes = crate::live_client::media_fetch::decode_data_image(png)
            .unwrap()
            .bytes;
        ws.workspace.transcript.attachment_images.insert(
            "row-7-media-0".into(),
            AttachmentImage {
                format: AttachmentImageFormat::Png,
                bytes,
            },
        );
        ws.group_chats
            .active_room
            .as_ref()
            .unwrap()
            .history
            .update(cx, super::super::history::RoomPart::invalidate);
    });
    draw(win, &mut vcx);
    let at = vcx
        .debug_bounds("transcript-inline-image-chip")
        .expect("room image")
        .center();
    let mods = Modifiers::none();
    vcx.simulate_mouse_down(at, MouseButton::Right, mods);
    vcx.simulate_mouse_up(at, MouseButton::Right, mods);
    vcx.run_until_parked();
    click(&mut vcx, "image-menu-copy-address");
    assert_eq!(
        vcx.read_from_clipboard().unwrap().text().as_deref(),
        Some(url)
    );
    assert!(
        vcx.debug_bounds("transcript-inline-image").is_none(),
        "room displays a hidden chat image"
    );
    upd(win, &mut vcx, |ws, cx| {
        crate::image_context_menu::open(ws, "row-7-media-0", "photo", at, cx);
        assert!(ws.image_lightbox.menu.is_none());
    });
}
