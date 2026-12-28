# First real live voice call checklist

At most 8 steps per engine. Complete each step against a harmless test chat (not a production host or sensitive directory) before relying on live voice. OpenAI GPT-Live is not built in Hermes Wings yet (its gateway requires WebRTC).

Note on **Auto**: when `voice.voice_chat_mode` is `auto`, pressing Talk starts the first available live engine in the profile (`grok-live`, then `gemini-live`, skipping `gpt-live` and never `elevenlabs-live`) and bills that account once connected; pick `chained` or a specific engine in Settings first if you do not want Auto to choose one.

## Grok Voice (`grok-live`, xAI)

1. In Settings, pick **Grok Voice** explicitly (avoid `auto` for the first test) and confirm the expected xAI key or plan is selected.
2. Start a fresh 1:1 chat (not a group chat), press Talk, and confirm the microphone icon opens only **after** the greeting connects.
3. Ask a read-only question (for example, "What time is it?"), confirm it becomes a normal chat turn, and interrupt the spoken reply to verify playback stops.
4. Trigger a harmless command approval (for example, `echo hello`) on a non-device backend with **no headset** (speakers on): stay silent while it reads aloud and confirm echo of `"Say yes or no"` does **not** approve it.
5. Verify the voice reads the **real command** (`run echo hello`), not a model summary; say `"yes, but not that"` and confirm it denies instead of allowing.
6. Trigger the approval again, wait until it finishes speaking, say `"yes"`, and confirm it allows **once** (never `always`).
7. Trigger a long (>160 chars) or multi-line command, a `device` command, or an `always`-only card; confirm it tells you to look at the screen and ignores `"yes"`.
8. End the call (and also test closing the window and quitting): confirm the OS microphone indicator turns off immediately and check the xAI usage/billing dashboard shows the session closed and no short-lived token appears in toasts or logs.

## Gemini Live (`gemini-live`, Google)

1. In Settings, pick **Gemini Live** explicitly and confirm the intended Google AI Studio key/tier (free vs paid) and Live model.
2. Start a fresh 1:1 chat, press Talk, wait for the greeting, and confirm the microphone indicator opens only after connection.
3. Ask a simple question and verify the transcript splits cleanly without duplicating sentences or looping reconnects.
4. Trigger a harmless command approval (`echo hello`) with speakers on: confirm it reads the real command aloud (note Gemini is model-mediated and may paraphrase on a real call—verify on screen if unsure) and that speaking `"yes"` **while** it is reading does **not** approve.
5. Say `"yes"` followed by `" ... but not that"` without a long pause; confirm the card is **not** approved while you are still speaking.
6. Wait past a read-out, say `"yes"` cleanly, and confirm `approval.respond` allows **once** only.
7. Trigger a multi-job schedule card or a `device` command, and confirm it directs you to the screen and ignores `"yes"`.
8. Mute the call, sleep the laptop for >15 seconds, then wake (and separately click End): confirm the call hangs up, the microphone stays off, and Google AI Studio shows no lingering session or leaked token.

## ElevenLabs Realtime (`elevenlabs-live`, ElevenLabs)

1. In Settings, pick **ElevenLabs Realtime** explicitly (Auto never selects it so a TTS-only key is not billed by surprise) and confirm your plan's per-minute rate and burst settings.
2. Start a fresh 1:1 chat, press Talk, and confirm the connection succeeds (`Sec-WebSocket-Protocol` auth) and plays the greeting.
3. Speak one sentence and confirm the transcript does **not** echo `<system>` instruction text or duplicate the line.
4. Trigger a harmless command approval (`echo hello`) with speakers on: stay silent during playback and confirm it reads the real command verbatim (not paraphrased) and echo does **not** approve it.
5. Say `"always allow"` and confirm the card stays open; then trigger an approval, wait for playback to finish, say `"yes"`, and confirm it allows **once**.
6. Switch to a group chat or another agent mid-call; confirm the call immediately hangs up, the microphone closes, and the previous card is untouched.
7. Leave a call completely silent for 5 minutes (optional quick check) or press End / quit the app, verifying the idle timeout or End closes the socket (do not leave ElevenLabs open—the call stays billed until the 5-minute idle timeout, hang-up, or the vendor's own idle disconnect).
8. Check the ElevenLabs dashboard to confirm the call duration stopped when you hung up and verify no short-lived token appears in any error toast or log.
