//! Sound inside the engines' JSON messages. Runs on the socket's thread, so the window's thread
//! never decodes audio.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::session::Engine;

/// Rate of the microphone in Wings.
const MIC_RATE: u32 = 16_000;

/// A server message with its sound taken out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Incoming {
    pub json: Value,
    pub sound: Vec<i16>,
}

fn samples(value: &mut Value) -> Vec<i16> {
    let Value::String(text) = value.take() else {
        return Vec::new();
    };
    let bytes = STANDARD.decode(text).unwrap_or_default();
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs.iter().map(|b| i16::from_le_bytes(*b)).collect()
}

/// Reads one server message. Anything that is not JSON is ignored, as on Desktop.
pub fn read(engine: Engine, bytes: &[u8]) -> Option<Incoming> {
    let mut json: Value = serde_json::from_slice(bytes).ok()?;
    let mut sound = Vec::new();
    if engine == Engine::Gemini {
        let parts = json["serverContent"]["modelTurn"]["parts"].as_array_mut();
        for part in parts.into_iter().flatten() {
            let mime = part["inlineData"]["mimeType"].as_str().unwrap_or_default();
            if mime.starts_with("audio/pcm") {
                sound.extend(samples(&mut part["inlineData"]["data"]));
            }
        }
    } else if matches!(
        json["type"].as_str(),
        Some("response.audio.delta" | "response.output_audio.delta")
    ) {
        let key = ["delta", "audio"]
            .into_iter()
            .find(|k| json[*k].is_string());
        sound = key.map(|k| samples(&mut json[k])).unwrap_or_default();
    }
    Some(Incoming { json, sound })
}

/// Turns microphone samples into messages for one engine.
#[derive(Debug)]
pub struct Encoder {
    engine: Engine,
    /// The last sample of the piece before, for raising the rate without clicks.
    last: i16,
}

impl Encoder {
    pub const fn new(engine: Engine) -> Self {
        Self { engine, last: 0 }
    }

    /// 16 kHz to 24 kHz: three samples for every two.
    fn raise(&mut self, pcm: &[i16]) -> Vec<i16> {
        let count = pcm.len() * 3 / 2;
        let at = |i: usize| f32::from(if i == 0 { self.last } else { pcm[i - 1] });
        let out = (0..count).map(|n| {
            let (whole, part) = (n * 2 / 3, (n * 2 % 3) as f32 / 3.0);
            (at(whole) * (1.0 - part) + at(whole + 1) * part) as i16
        });
        let out = out.collect();
        self.last = pcm.last().copied().unwrap_or(self.last);
        out
    }

    pub fn audio(&mut self, pcm: &[i16]) -> String {
        let raised;
        let pcm = if self.engine == Engine::ElevenLabs {
            raised = self.raise(pcm);
            &raised
        } else {
            pcm
        };
        let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        let data = STANDARD.encode(bytes);
        let message = if self.engine == Engine::Gemini {
            let mime = format!("audio/pcm;rate={MIC_RATE}");
            json!({"realtimeInput": {"audio": {"data": data, "mimeType": mime}}})
        } else {
            json!({"type": "input_audio_buffer.append", "audio": data})
        };
        message.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_is_taken_out_of_both_message_formats() {
        let data = STANDARD.encode([1, 0, 255, 255]);
        for kind in ["response.audio.delta", "response.output_audio.delta"] {
            let raw = json!({"type": kind, "delta": data, "item_id": "i1"}).to_string();
            let got = read(Engine::Grok, raw.as_bytes()).unwrap();
            assert_eq!(
                (got.sound, &got.json["item_id"]),
                (vec![1, -1], &json!("i1"))
            );
        }
        let part = |mime: &str| json!({"inlineData": {"mimeType": mime, "data": data}});
        let parts = [part("audio/pcm;rate=24000"), part("image/png")];
        let raw = json!({"serverContent": {"modelTurn": {"parts": parts}}}).to_string();
        assert_eq!(read(Engine::Gemini, raw.as_bytes()).unwrap().sound, [1, -1]);
        assert_eq!(read(Engine::Grok, b"\xff"), None);
        // Words are never read as sound.
        let words = json!({"type": "response.audio_transcript.delta", "delta": "aGk="}).to_string();
        let got = read(Engine::Grok, words.as_bytes()).unwrap();
        assert_eq!((got.sound.len(), &got.json["delta"]), (0, &json!("aGk=")));
    }

    #[test]
    fn each_engine_gets_its_rate_and_message() {
        let sent = |engine, pcm: &[i16]| -> Value {
            serde_json::from_str(&Encoder::new(engine).audio(pcm)).unwrap()
        };
        let grok = sent(Engine::Grok, &[1, -1]);
        assert_eq!(grok["audio"], STANDARD.encode([1, 0, 255, 255]));
        let gemini = sent(Engine::Gemini, &[1]);
        let audio = &gemini["realtimeInput"]["audio"];
        assert_eq!(audio["mimeType"], "audio/pcm;rate=16000");
        // A steady ramp stays a ramp across pieces.
        let mut encoder = Encoder::new(Engine::ElevenLabs);
        let ramp: Vec<i16> = (1..=320).map(|n| n * 30).collect();
        let mut all = encoder.raise(&ramp[..160]);
        all.extend(encoder.raise(&ramp[160..]));
        assert_eq!(all.len(), 480);
        assert!(all.windows(2).all(|w| (w[1] - w[0] - 20).abs() <= 1));
    }
}
