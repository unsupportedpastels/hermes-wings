//! A rejected Older page is evidence about widths only. Never keep the prefix,
//! advance a cursor, or use a claimed row count from it.
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::fmt;

/// Count complete leading messages in at most the already decoded excess. Leave
/// some slack for changes in the envelope. If the page changes on retry this can
/// underestimate a useful width; only the new, fully validated reply is used.
pub(super) fn count(prefix: &[u8]) -> usize {
    let mut rows = 0;
    let Some(len) = prefix.len().checked_sub(512) else {
        return 0;
    };
    let mut de = serde_json::Deserializer::from_slice(&prefix[..len]);
    match de.deserialize_map(Count(&mut rows)) {
        Err(e) if e.is_eof() => rows,
        _ => 0,
    }
}

// Require a recognizable wire row, skipping nested values without building a tree.
#[derive(serde::Deserialize)]
struct Message<'a> {
    #[serde(rename = "id")]
    _id: std::num::NonZeroU64,
    #[serde(rename = "role")]
    _role: &'a str,
}

struct Count<'a>(&'a mut usize);
impl<'de> DeserializeSeed<'de> for Count<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<(), D::Error> {
        de.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for Count<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a page or messages array")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<&str>()? {
            if key == "messages" {
                return map.next_value_seed(self);
            }
            map.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<Message<'_>>()?.is_some() {
            *self.0 += 1;
        }
        // Not cut inside messages: don't use this observation.
        *self.0 = 0;
        Ok(())
    }
}

/// Stay on the halving ladder. If cutting k leading rows still leaves over
/// budget, don't issue the intermediate requests that cut at most k rows.
/// Keep the same hold width as stepping through the ladder; never skip the
/// minimum normal request or escalate from a prediction.
pub(super) fn shrink(width: usize, minimum: usize, rows: usize) -> (usize, usize) {
    let mut hold = width;
    let mut next = (width / 2).max(minimum);
    while next > minimum && rows < width && width - next <= rows {
        hold = next;
        next = (next / 2).max(minimum);
    }
    (hold, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_messages_inside_the_excess_count() {
        let prefix = br#"{"pagination":{"returned":999},"messages":[{"id":1,"role":"user","data":[{},"}, {"]},"#;
        assert_eq!(count(prefix), 0);
        for (suffix, expected) in [
            (r#"{"id":2,"role":"cut"#, 1),
            (r#"{"role":"user"},"#, 0),
            (r#"{"id":2,"role":"user"}]"#, 0),
            ("?", 0),
        ] {
            let excess = [prefix.as_slice(), suffix.as_bytes(), &[b'x'; 512]].concat();
            assert_eq!(count(&excess), expected, "{suffix}");
        }
    }

    #[test]
    fn never_skip_the_normal_minimum_or_use_an_impossible_count() {
        assert_eq!(shrink(15, 1, 7), (15, 7));
        assert_eq!(shrink(15, 1, 8), (7, 3));
        assert_eq!(shrink(15, 1, 14), (3, 1));
        assert_eq!(shrink(15, 1, 15), (15, 7));
    }
}
