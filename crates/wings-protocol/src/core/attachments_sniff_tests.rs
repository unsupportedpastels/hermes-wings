use super::*;
#[test]
fn rejects_spoofed_images_and_keeps_text_files() {
    let rd = |n: &str, d: &[u8]| {
        let (name, data) = (n.into(), d.into());
        Local::read(Attachment::Bytes { name, data }, 25)
    };
    let is = |n, d, k| rd(n, d).unwrap().kind_str() == k;
    let no = |n, d| rd(n, d).is_err();
    let (p, j) = (b"\x89PNG\r\n\x1a\n", b"\xff\xd8\xff\xe0");
    let w = b"RIFF\0\0\0\0WAVE";
    let s = sniff_image_format;
    assert!(s(p) == Some("png") && s(b"\x89PNG").is_none() && s(j) == Some("jpg"));
    assert!(s(b"\xff\xd8").is_none() && is("a.PNG", p, "image") && is("b.jpeg", j, "image"));
    assert!(is("c.gif", b"GIF89a", "image") && is("d.webp", b"RIFF\0\0\0\0WEBP", "image"));
    let txt_png = rd("p.txt", p).unwrap();
    assert!(txt_png.kind_str() == "file" && txt_png.raw_image.is_none());
    assert!(is("Makefile", b"all:", "file") && is("bom.txt", b"\xef\xbb\xbfhi", "file"));
    assert!(is("note.txt", b"BM note", "file") && is("clip.amr", b"#!AMR\n", "audio"));
    assert!(no("x.png", j) && no("x.jpg", p) && no("x.webp", w) && no("x.png", b"BM"));
    assert!(no("x.png", b"\x7fELF") && no("x.png", b"MZ\x90\0") && no("x.png", b"#!/bin/sh"));
    assert!(no("x.png", b"\xcf\xfa\xed\xfe") && no("x.png", b"\xef\xbb\xbfhi"));
    assert!(no("x.png", b"  <svg/>") && no("x.gif", b"<html>"));
    assert!(no("x.mp4", b"\x7fELF") && no("x.mp4", b"<svg/>") && no("x.amr", b"#!/bin/sh"));
}
