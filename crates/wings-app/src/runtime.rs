//! GPUI-free async runtime adapter bridging `wings-protocol` and `wings-platform`.
use async_channel::{Receiver, Sender};
use runtime_redact::{
    DqState, auth_next, auth_scheme, find_unescaped_quote, is_quote_closed, looks_like_secret,
    open_quote_in, sanitize_inline, split_token_punctuation,
};
use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use wings_platform::{app_log, services};
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase};
use wings_protocol::{api, credentials, transport};

#[path = "runtime_redact.rs"]
mod runtime_redact;
const MAX_DRAIN_EVENTS: usize = 128;
const MAX_DRAIN_BUDGET: Duration = Duration::from_millis(3);
const TOKEN_LEAD: &[char] = &['(', '[', '{', '"', '\'', '<'];
const TOKEN_TRAIL: &[char] = &[')', ']', '}', '"', '\'', '>', ',', ';', '.', ':', '!', '?'];
const SENSITIVE_KEYS: &str = "token,accesstoken,refreshtoken,sessiontoken,idtoken,apikey,xapikey,xauthtoken,xaccesstoken,xhermessessiontoken,cfaccessclientsecret,cfaccessjwtassertion,password,passwd,secret,clientsecret,authorization,proxyauthorization,cookie,setcookie,ticket,wsticket,jwt,codeverifier";
/// Coalescing wakeup signal for the UI event loop.
#[derive(Clone)]
pub struct Wake(Sender<()>);
impl Wake {
    /// Schedules a single wakeup without blocking when one is already queued.
    pub fn signal(&self) {
        let _ = self.0.try_send(());
    }

    /// A background upload may outlive the runtime, but must not keep its pump alive.
    pub(crate) fn weak_signal(&self) -> std::sync::Arc<dyn Fn() + Send + Sync> {
        let wake = self.0.downgrade();
        std::sync::Arc::new(move || {
            if let Some(sender) = wake.upgrade() {
                let _ = sender.try_send(());
            }
        })
    }
}
/// Ordered protocol event inbox paired with its coalescing wakeup handle.
pub struct Inbox {
    events: api::Rx,
    pub wake: Wake,
}
impl Inbox {
    /// Starts the `wings-protocol` transport worker wrapped in `wings-platform` local services.
    pub fn open() -> (api::Tx, Self, Receiver<()>, services::Services) {
        let (tx, rx) = async_channel::bounded(1);
        let wake = Wake(tx);
        let socket = wake.clone();
        let signal = services::Signal::default();
        let pipes = transport::start(signal.waker());
        let (commands, events, services) = signal.wrap(pipes, move || socket.signal());
        (commands, Self { events, wake }, rx, services)
    }
    /// Wraps an existing event receiver in an [`Inbox`] paired with its wakeup receiver.
    pub fn from_channel(events: api::Rx) -> (Self, Receiver<()>) {
        let (tx, rx) = async_channel::bounded(1);
        let wake = Wake(tx);
        (Self { events, wake }, rx)
    }
    /// Builds an in-memory inbox fed directly without spawning transport or broker threads.
    pub fn for_test() -> (std::sync::mpsc::Sender<api::Event>, Self, Receiver<()>) {
        let (events_tx, events) = std::sync::mpsc::channel();
        let (inbox, ready) = Self::from_channel(events);
        (events_tx, inbox, ready)
    }
    /// Drains queued events in order up to the per-frame batch and time budget.
    pub fn drain(&self, mut apply: impl FnMut(api::Event)) -> usize {
        let start = Instant::now();
        let mut count = 0;
        while let Ok(msg) = self.events.try_recv() {
            log_connection_event(&msg);
            apply(msg);
            count += 1;
            if count == MAX_DRAIN_EVENTS || start.elapsed() >= MAX_DRAIN_BUDGET {
                self.wake.signal();
                break;
            }
        }
        count
    }
}
fn connection_log_line(event: &api::Event) -> Option<String> {
    match event {
        api::Event::Connected => Some("[gateway] connected".to_owned()),
        api::Event::Disconnected(reason) => match sanitize_error_message(reason, &[]) {
            s if s.is_empty() => Some("[gateway] disconnected".to_owned()),
            s => Some(format!("[gateway] disconnected: {s}")),
        },
        _ => None,
    }
}
fn log_connection_event(event: &api::Event) {
    if !credentials::os_keychain_denied()
        && let Some(line) = connection_log_line(event)
        && let Some(dir) = app_log::config_dir()
    {
        let _ = app_log::append_connection_line_in(&dir, &line);
    }
}
/// Owned handle for the running transport and local service broker threads.
pub struct RuntimeHandle {
    commands: api::Tx,
    inbox: Inbox,
    ready: Receiver<()>,
    services: services::Services,
}
impl RuntimeHandle {
    /// Starts the runtime via [`Inbox::open`].
    pub fn start() -> Self {
        let (c, i, r, s) = Inbox::open();
        Self::from_parts(c, i, r, s)
    }
    /// Assembles a [`RuntimeHandle`] from pre-built components.
    pub fn from_parts(c: api::Tx, i: Inbox, r: Receiver<()>, s: services::Services) -> Self {
        let (commands, inbox, ready, services) = (c, i, r, s);
        Self {
            commands,
            inbox,
            ready,
            services,
        }
    }
    /// Borrows the outbound protocol command sender.
    pub fn commands(&self) -> &api::Tx {
        &self.commands
    }
    /// Borrows the inbound protocol event inbox.
    pub fn inbox(&self) -> &Inbox {
        &self.inbox
    }
    /// Borrows the coalesced wakeup receiver.
    pub fn ready(&self) -> &Receiver<()> {
        &self.ready
    }
    /// Borrows the local service broker handle.
    pub fn services(&self) -> &services::Services {
        &self.services
    }
    /// Sends an arbitrary protocol command to the transport worker.
    pub fn send(&self, command: api::Command) -> Result<(), String> {
        let err = |_| "runtime command channel closed".to_owned();
        self.commands.send(command).map_err(err)
    }
    /// Initiates a connection to `connection`.
    pub fn connect(&self, connection: api::Connection) -> Result<(), String> {
        self.send(api::Command::Connect(connection))
    }
    /// Requests a clean disconnect from the active gateway, if any.
    pub fn disconnect(&self) -> Result<(), String> {
        self.send(api::Command::Disconnect)
    }
    /// Drains queued protocol events in order.
    pub fn drain(&self, apply: impl FnMut(api::Event)) -> usize {
        self.inbox.drain(apply)
    }
    /// Closes the command/event channels and joins the service broker worker.
    pub fn shutdown(self) {
        let (c, i, r, mut s) = (self.commands, self.inbox, self.ready, self.services);
        // Ignore late completions even if another worker still owns a wake sender.
        r.close();
        let _ = c.send(api::Command::Disconnect);
        drop((c, i));
        s.shutdown();
        drop(r);
    }
}
/// Opens a [`credentials::CredentialStore`], returning an ephemeral store when denied.
pub fn open_credential_store(dir: Option<PathBuf>) -> credentials::CredentialStore {
    if credentials::os_keychain_denied() {
        credentials::CredentialStore::ephemeral()
    } else if let Some(dir) = dir {
        credentials::CredentialStore::open_dir(dir)
    } else {
        credentials::CredentialStore::open_default()
    }
}
/// Strips userinfo, query parameters, and fragments from a gateway URL.
pub(crate) fn redact_display_url(raw: &str) -> String {
    let owned = strip_ctrl(raw, false);
    let t = owned.trim();
    let (base, sfx) = t
        .find(['?', '#'])
        .map_or((t, ""), |i| (&t[..i], &t[i + 1..]));
    let (mut pfx, rest) = base
        .split_once("://")
        .map_or((None, base), |(s, r)| (Some(s), r));
    let mut flag_pfx = None;
    if let Some(mut p) = pfx {
        if let Some((flag, after)) = p.starts_with("--").then(|| p.split_once('=')).flatten() {
            if flag.contains(':') {
                return "[redacted]".to_owned();
            }
            flag_pfx = Some(flag);
            p = after.trim_start();
            pfx = Some(p);
        }
        let ok_s = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.');
        if !p.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) || !p.bytes().all(ok_s) {
            return match flag_pfx {
                Some(f) => format!("{f}=[redacted]"),
                None => "[redacted]".to_owned(),
            };
        }
    }
    let (auth, sep) = match rest.find(['/', '\\']) {
        Some(i) => (&rest[..i], Some(i)),
        None => (rest, None),
    };
    let body = if !auth.contains('@') && has_non_port_colon(auth) {
        let p = sep.and_then(|i| rest[i + 1..].rsplit_once('@').map(|(_, h)| h));
        let ok = |r: &str| !r.is_empty() && !r.contains([':', '/', '\\', ' ']);
        let cli = rest.starts_with("--") || strip_ci(rest, "hermes:").is_some_and(ok);
        let hide = sfx.contains('@') && (pfx.is_some() || !cli);
        p.unwrap_or(if hide { "[redacted]" } else { rest })
            .to_owned()
    } else {
        let h = auth.rsplit('@').next().unwrap_or(auth);
        sep.map_or_else(|| h.to_owned(), |i| format!("{h}{}", &rest[i..]))
    };
    match (flag_pfx, pfx) {
        (Some(f), Some(s)) => format!("{f}={s}://{body}"),
        (Some(f), None) => format!("{f}={body}"),
        (None, Some(s)) => format!("{s}://{body}"),
        (None, None) => body,
    }
}
fn has_non_port_colon(auth: &str) -> bool {
    let port = |p: &str| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok();
    if let Some(a) = auth.strip_prefix('[') {
        let v6 = |b: u8| b.is_ascii_hexdigit() || matches!(b, b':' | b'.');
        let bad = |(h, r): (&str, &str)| {
            h.is_empty()
                || !h.bytes().all(v6)
                || (!r.is_empty() && !r.strip_prefix(':').is_some_and(port))
        };
        return a.split_once(']').is_none_or(bad);
    }
    auth.split_once(':').is_some_and(|(_, p)| !port(p))
}
fn strip_ctrl(raw: &str, keep_ws: bool) -> Cow<'_, str> {
    let keep = |c: char| {
        (!c.is_control() && !Client::is_bidi_or_invisible(c)) || (keep_ws && c.is_whitespace())
    };
    if raw.chars().all(keep) {
        return raw.into();
    }
    let (b, mut i, mut out) = (raw.as_bytes(), 0, String::with_capacity(raw.len()));
    let run = |j, lo, hi, skip| {
        b[j..]
            .iter()
            .take_while(|&&x| (lo..=hi).contains(&x) && x != skip)
            .count()
    };
    while i < b.len() {
        let (b0, b1) = (b[i], b.get(i + 1).copied());
        let (esc, c1) = (
            b0 == 0x1b && b1 == Some(b'['),
            b0 == 0xc2 && b1 == Some(0x9b),
        );
        if esc || c1 {
            let mut j = i + 2;
            j += run(j, 0x30, 0x3f, b'?');
            j += run(j, 0x20, 0x2f, b'#');
            let fin = |&f| (j > i + 2 || b"mHJK".contains(&f)) && (0x41..=0x7e).contains(&f);
            i = if b.get(j).is_some_and(fin) {
                j + 1
            } else {
                i + 1 + usize::from(c1)
            };
        } else if let Some(c) = raw[i..].chars().next() {
            keep(c).then(|| out.push(c));
            i += c.len_utf8();
        }
    }
    out.into()
}
fn redact_pass(text: &str, secrets: &[&str], skip_placeholders: bool) -> String {
    Client::redact_credential_shapes(&Client::scrub_literals(text, secrets, skip_placeholders))
}
/// Strips raw tokens, credential shapes, auth credentials, sensitive assignments, and URL userinfo.
/// Runs `redact -> sanitize -> redact` so control/bidi stripping cannot stitch secrets together.
pub(crate) fn sanitize_error_message(raw: &str, secrets: &[&str]) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let pre = redact_pass(trimmed, secrets, false);
    let cleaned = strip_ctrl(&pre, true);
    let text = cleaned.trim();
    if text.is_empty() {
        return String::new();
    }
    let (mut out, mut mode, mut first) = (String::with_capacity(text.len()), 0u8, true);
    let (mut in_quote, mut miss_quote, mut dq) = (None, [false; 2], DqState::default());
    let (tb, mut off) = (text.as_bytes(), 0usize);
    let has_close = |q: u8, r_off: usize, dq_end: Option<usize>, miss: &mut [bool; 2]| {
        if q == b'\''
            && let Some(e) = dq_end
        {
            return e > r_off && find_unescaped_quote(&text[r_off..e], q).is_some();
        }
        let m = &mut miss[usize::from(q == b'\'')];
        let ok = !*m && find_unescaped_quote(&text[r_off..], q).is_some();
        *m = !ok;
        ok
    };
    while off < text.len() {
        let split = text[off..]
            .find(char::is_whitespace)
            .unwrap_or(text.len() - off);
        let (p_start, p_end) = (off, off + split);
        let part = &text[p_start..p_end];
        off = text.len() - text[p_end..].trim_start().len();
        if !std::mem::take(&mut first) {
            out.push(' ');
        }
        let (mut q_opt, mut qp, mut q_base) = (in_quote, part, p_start);
        if q_opt.is_none()
            && matches!(mode, 1 | 3)
            && let Some(&q) = part.as_bytes().first().filter(|c| b"\"'".contains(c))
        {
            dq.step_to(tb, p_start);
            let lim = (q == b'\'').then(|| dq.limit_for(p_start)).flatten();
            let rel_end = lim.map_or(part.len(), |e| e.min(p_end) - p_start);
            if find_unescaped_quote(&part[1..rel_end], q).is_some() {
                out.push(q as char);
                (q_opt, qp, q_base) = (Some(q), &part[1..], p_start + 1);
            } else if let Some(abs_lim) = lim
                && abs_lim <= p_end
            {
                out.push(q as char);
                if rel_end > 1 {
                    out.push_str("[redacted]");
                }
                let tail_base = p_start + rel_end;
                let (next, oq) =
                    sanitize_inline(text, tail_base, &part[rel_end..], &mut dq, &mut out);
                let lim_after = dq.limit_for(p_end.saturating_sub(1));
                in_quote = oq.filter(|&c| has_close(c, off, lim_after, &mut miss_quote));
                mode = if in_quote.is_none() { next } else { 0 };
                continue;
            }
        }
        if let Some(q) = q_opt {
            if let Some(c) = find_unescaped_quote(qp, q) {
                out.extend([if c > 0 { "[redacted]" } else { "" }, &qp[c..=c]]);
                let tail_base = q_base + c + 1;
                dq.skip_to(tail_base);
                let (next, oq) = sanitize_inline(text, tail_base, &qp[c + 1..], &mut dq, &mut out);
                let lim = dq.limit_for(p_end.saturating_sub(1));
                in_quote = oq.filter(|&c| has_close(c, off, lim, &mut miss_quote));
                mode = if in_quote.is_none() { next } else { 0 };
            } else {
                out.push_str("[redacted]");
            }
            continue;
        }
        let (lead, core, trail) = split_token_punctuation(part);
        let sch = auth_scheme(core);
        if matches!(mode, 1 | 3) {
            dq.step_to(tb, p_start);
            let lim = dq.limit_for(p_start);
            let opened =
                open_quote_in(lead, part).filter(|&q| has_close(q, off, lim, &mut miss_quote));
            if core == "redacted" && lead.ends_with('[') && trail.starts_with(']') {
                out.push_str(part);
                (in_quote, mode) = (opened, 0);
            } else if !core.is_empty() {
                out.extend([lead, "[redacted]", trail]);
                let ok = opened.is_none() && !is_quote_closed(lead, trail);
                (in_quote, mode) = (opened, if ok { auth_next(mode == 3, sch) } else { 0 });
            } else {
                out.push_str(part);
                mode = if part.contains(['"', '\'']) { 0 } else { mode };
            }
            continue;
        }
        if !is_quote_closed(lead, trail) && (sch == 1 || (sch == 2 && trail.is_empty())) {
            out.push_str(part);
            mode = sch;
            continue;
        }
        let start = out.len();
        let (next, open_q) = sanitize_inline(text, p_start, part, &mut dq, &mut out);
        let bare = mode == 2 && next == 0 && open_q.is_none() && &out[start..] == part;
        if bare && looks_like_secret(core) {
            out.truncate(start);
            out.extend([lead, "[redacted]", trail]);
            dq.step_to(tb, p_start);
            let lim = dq.limit_for(p_start);
            let opened =
                open_quote_in(lead, part).filter(|&q| has_close(q, off, lim, &mut miss_quote));
            (in_quote, mode) = (opened, 0);
        } else {
            let lim = dq.limit_for(p_end.saturating_sub(1));
            in_quote = open_q.filter(|&q| has_close(q, off, lim, &mut miss_quote));
            mode = if in_quote.is_none() { next } else { 0 };
        }
    }
    redact_pass(&out, secrets, true)
}
fn strip_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &s[prefix.len()..])
}
/// Extracts a literal loopback `SocketAddr` string (`127.0.0.1:PORT` or
/// `[::1]:PORT`) for `local_attach::Setup::connect` when `raw` targets an
/// unencrypted local gateway with no path or userinfo.
pub(crate) fn extract_loopback_addr(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.contains(['?', '#', '@', '%']) {
        return None;
    }
    let rest = match strip_ci(t, "http://").or_else(|| strip_ci(t, "ws://")) {
        Some(r) => r,
        None if t.contains("://") => return None,
        None => t,
    }
    .trim_end_matches('/');
    let cand = (!rest.contains('/')).then(|| {
        strip_ci(rest, "localhost:").map_or_else(|| rest.into(), |p| format!("127.0.0.1:{p}"))
    })?;
    let a: SocketAddr = cand.parse().ok()?;
    (a.ip().is_loopback() && a.port() > 0).then(|| a.to_string())
}
/// Classifies a gateway URL as `"local"` (loopback or unset) or `"remote"`.
pub(crate) fn gateway_bridge_mode(url: Option<&str>) -> &'static str {
    let Some(raw) = url.map(str::trim).filter(|s| !s.is_empty()) else {
        return "local";
    };
    if extract_loopback_addr(raw).is_some() {
        // An SSH machine is reached through a loopback address here.
        let ssh = wings_protocol::ssh_remote::is_ssh(raw);
        return ["local", "remote"][usize::from(ssh)];
    }
    let clean = redact_display_url(raw);
    let ns = clean.split_once("://").map_or(clean.as_str(), |(_, r)| r);
    let hp = ns.split(['/', '\\', '?', '#']).next().unwrap_or("");
    let host = match hp.strip_prefix('[') {
        Some(r) => r.split(']').next().unwrap_or(r),
        None => hp.split(':').next().unwrap_or(hp),
    };
    let v4 = |ip: Ipv4Addr| ip.is_loopback() || ip.is_unspecified();
    let is_ip = |ip: IpAddr| match ip {
        IpAddr::V4(a) => v4(a),
        IpAddr::V6(a) => {
            a.is_loopback() || a.is_unspecified() || a.to_ipv4_mapped().is_some_and(v4)
        }
    };
    let lh = host.strip_suffix('.').unwrap_or(host);
    let loc =
        host.is_empty() || lh.eq_ignore_ascii_case("localhost") || host.parse().is_ok_and(is_ip);
    if loc { "local" } else { "remote" }
}
/// Transitions `client` to connect to `conn`, keeping `phase` accurate.
pub(crate) fn dial_client(c: &mut Client, conn: Connection) {
    let u = conn.url.split('#').next().unwrap_or("").trim();
    let (t, o) = (&conn.token, conn.oauth);
    let same =
        crate::workspace_actions::session_actions::connection_notice_glue::is_same_backend_redial(
            c, &conn,
        );
    if c.phase == Phase::Setup {
        c.connect(conn);
    } else if !same || c.retarget(u.into(), t.clone(), o).is_none() {
        c.disconnect();
        c.connect(conn);
    }
}
#[cfg(test)]
#[path = "runtime_dial_tests.rs"]
mod dial_tests;
#[cfg(test)]
#[path = "runtime_redact_tests.rs"]
mod redact_tests;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redact_display_url_handles_slash_in_password_and_path_at_signs() {
        crate::install_test_guards();
        let u = redact_display_url;
        let hp = "https://u:p/ss@host/path https://u:p/s@s@host/path https://u:/ss@host/path https://:p/ss@host/path";
        assert!(hp.split_whitespace().all(|r| u(r) == "https://host/path"));
        assert_eq!(
            u("https://u:p/s/s@host:8443/path?token=abc#frag"),
            "https://host:8443/path"
        );
        assert_eq!(u("u:p/ss@127.0.0.1:8642/api?k=1"), "127.0.0.1:8642/api");
        assert_eq!(
            u("https://host:8642/api?token=abc"),
            "https://host:8642/api"
        );
        let keep = "https://host/docs/user@example.com https://host:8642/docs/user@example.com https://[::1]:8642/docs/user@example.com";
        assert!(keep.split_whitespace().all(|r| u(r) == r));
        let (input, expected) = (
            "https://alice:***@gw.example.test:8443/docs/user@example.com",
            "https://gw.example.test:8443/docs/user@example.com",
        );
        assert_eq!(u(input), expected);
    }
    #[test]
    fn sanitize_error_message_scans_urls_linearly_and_redacts_extra_keys() {
        crate::install_test_guards();
        // Four times the text may take about four times as long, not sixteen times. The best of
        // several runs, because other programs use the processor too.
        let best = |sample: &str| {
            let once = |_| {
                let t0 = Instant::now();
                assert!(sanitize_error_message(sample, &[]) == sample);
                t0.elapsed()
            };
            (0..5).map(once).min().unwrap_or_default()
        };
        let samples = |n: usize| {
            let adv = "http://u:p,r=".repeat(n);
            ["http://a,".repeat(n), format!("{adv},http://v:w"), adv]
        };
        for (short, long) in samples(5_000).iter().zip(&samples(20_000)) {
            let (short, long) = (best(short), best(long));
            assert!(long < short * 10, "{short:?} {long:?}");
        }
        let sec = &["secret123"][..];
        for (input, secrets, expected) in [
            (
                "https://u:p,w@host/path,https://host2",
                &[][..],
                "https://host/path,https://host2",
            ),
            (
                "https://u:p,x,https://v:w,y@h",
                &[][..],
                "https://u:p,x,https://h",
            ),
            (
                "client_secret=s1 x-api-key: k2 id_token=t3",
                &[][..],
                "client_secret=[redacted] x-api-key: [redacted] id_token=[redacted]",
            ),
            ("token= abc", &[][..], "token= [redacted]"),
            (
                "client_secret= sec1 ok",
                &[][..],
                "client_secret= [redacted] ok",
            ),
            ("token=", &[][..], "token="),
            ("token=secret123, ok", sec, "token=[redacted], ok"),
            ("[token=secret123]", sec, "[token=[redacted]]"),
            ("token=secret123extra", sec, "token=[redacted]"),
            ("token= secret123", sec, "token= [redacted]"),
        ] {
            assert_eq!(sanitize_error_message(input, secrets), expected, "{input}");
        }
        let s = |r: &str, w: &str| {
            assert_eq!(sanitize_error_message(r, &[]), w.replace('$', "[redacted]"))
        };
        let ss = |r: &str, k: &[&str], w: &str| assert_eq!(sanitize_error_message(r, k), w);
        s(
            r#"{"password": "my secret pass", "user": "alice"} {"cookie": "a=1; session=xyz","token":"c d"} ok token="a b" ok token="a\" b" 'ok' {"authorization": "Digest u=a, r=b"}"#,
            r#"{"password": "$", "user": "alice"} {"cookie": "$","token":"$"} ok token="$" ok token="$" 'ok' {"authorization": "$"}"#,
        );
        let (bi, bo) = (
            r#"authorization: Bearer "s1 s2" ok"#,
            r#"authorization: $ "$" ok"#,
        );
        s(bi, bo);
        s(r#"token="unclosed ok"#, r#"token="$ ok"#);
        let ti = r#"token: "secret123 extra""#;
        ss(ti, sec, r#"token: "[redacted]""#);
        s(
            r#"{"accessToken":"a","refreshToken":"r","sessionToken":"s","idToken":"i","clientSecret":"c"}"#,
            r#"{"accessToken":"$","refreshToken":"$","sessionToken":"$","idToken":"$","clientSecret":"$"}"#,
        );
        ss("err tok12345", &["tok1", "tok12345"], "err [redacted]");
        let a = "Authorization";
        s(
            "GET /cb#access_token=frag5&ok=1 error:token=nest1 caf\u{00e9}:token=utf2 {\"msg\":\"token=jn3\",\"jwt\":\"j9\"} token tok:c9 token expired token \"sk-12 extra\" ok password: digest ok oauth expired",
            "GET /cb#access_token=$&ok=1 error:token=$ caf\u{00e9}:token=$ {\"msg\":\"token=$\",\"jwt\":\"$\"} token $ token expired token \"$ $\" ok password: $ ok oauth expired",
        );
        let i = format!(
            "token {a}: s1 invalid token X-Api-Key: k2 {a}:ApiKey ak10 Proxy-{a}=DPoP dp11 error:{a}:ApiKey ak12 CF-Access-Client-Secret: c1 CF-Access-JWT-Assertion: c2 ws-ticket=w3 api-key=a4 x-auth-token=x5 x-access-token=x6 passwd=p7"
        );
        let o = "token Authorization: $ invalid token X-Api-Key: $ Authorization:$ $ Proxy-Authorization=$ $ error:Authorization:$ $ CF-Access-Client-Secret: $ CF-Access-JWT-Assertion: $ ws-ticket=$ api-key=$ x-auth-token=$ x-access-token=$ passwd=$";
        s(&i, o);
        for sch in "ApiKey Api-Key DPoP HMAC Hawk OAuth Token Digest".split(' ') {
            s(&format!("{a}: {sch} sec9 ok"), &format!("{a}: $ $ ok"));
        }
        let t0 = Instant::now();
        let _ = sanitize_error_message(&"token=\"a ".repeat(20_000), &[]);
        assert!(t0.elapsed() < Duration::from_secs(2));
    }
    #[test]
    fn connection_log_lines_and_bearer_query_redaction() {
        use api::Event::{Connected, Disconnected};
        crate::install_test_guards();
        let cl = |e| connection_log_line(&e).unwrap();
        assert!(!open_credential_store(None).policy().on && cl(Connected) == "[gateway] connected");
        let empty = cl(Disconnected(String::new()));
        let tls = cl(Disconnected("Gateway TLS error".into()));
        assert!(empty == "[gateway] disconnected" && tls.ends_with(": Gateway TLS error"));
        let raw = "dial https://u:pw@h/ws?token=sec1 err:Bearer sec2";
        let leaky = cl(Disconnected(raw.into()));
        let disk = app_log::connection_line_for_disk(&leaky).unwrap();
        assert!(!leaky.contains("pw") && !leaky.contains("sec1") && !leaky.contains("sec2"));
        assert!(disk.ends_with(app_log::WITHHELD_REASON));
        let (u, f) = (redact_display_url, sanitize_error_message);
        let s = |r: &str, w: &str| assert_eq!(f(r, &[]), w.replace('$', "[redacted]"));
        assert_eq!(u("ws://127.0.0.1:8642?token=s"), "ws://127.0.0.1:8642");
        assert_eq!(u("https://h:8080/api?e=a@b"), "https://h:8080/api");
        let is_local = |x| gateway_bridge_mode(Some(x)) == "local";
        let lo2 = format!("https://{}:8443", Ipv4Addr::new(127, 0, 0, 2));
        assert!(gateway_bridge_mode(None) == "local" && is_local("") && is_local(&lo2));
        let lo = "https://[::1]:8443 https://[::]:8443 https://LOCALHOST:8443 https://localhost.:8443 https://[::ffff:127.0.0.1]:8443 https://[::ffff:0.0.0.0]:8443 https://u:p/s@127.0.0.1:8443 https://localhost\\evil.com";
        let rem = "https://[::2]:8443 https://[::ffff:192.0.2.1]:8443 https://[2001:db8::1]:8443 https://evil.com\\@127.0.0.1";
        assert!(lo.split_whitespace().all(is_local) && !rem.split_whitespace().any(is_local));
        let bad_u = "https://u:123456/s@h/api https://u:pw\\s@h/api https://h/api\x1b[31m\x00";
        assert!(bad_u.split_whitespace().all(|r| u(r) == "https://h/api"));
        s(
            "msg=\"Bearer s4\" GET /ws?token=s5 a;https://u:pw@h/ws?k=1&b=2 a&https://u:pw@h/ws?k=1 GET /cb?code=c9&state=ok",
            "msg=\"Bearer $\" GET /ws?token=$ a;https://h/ws a&https://h/ws GET /cb?code=$&state=ok",
        );
        s(
            "GET /cb#code=c9&code_verifier=v9 code=500 (code: 4401) err \x1b[token=s1 \x1b[31mtoken=s1 \u{009b}31mBearer\x1b[0m s2 \x00https://u:pw@h",
            "GET /cb#code=$&code_verifier=$ code=500 (code: 4401) err [token=$ token=$ Bearer $ https://h",
        );
        assert!(f("\x1b[31m  \x1b[0m", &[]).is_empty());
        let ov = f("err secret1234", &["secret1234", "dact"]);
        assert_eq!(ov, "err [redacted]");
        let many: Vec<String> = (0..5_000).map(|i| format!("t{i:04}-xyz")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let (hay, t0) = (format!("{} t4999-xyz", "x".repeat(50_000)), Instant::now());
        let res = f(&hay, &refs);
        let fast = t0.elapsed() < Duration::from_secs(2);
        assert!(res.ends_with("[redacted]") && !res.contains("t4999") && fast);
        let lb = extract_loopback_addr;
        assert!(lb("HTTP://LOCALHOST:8642/").as_deref() == Some("127.0.0.1:8642"));
        assert!(lb("WS://[::1]:8642").as_deref() == Some("[::1]:8642"));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (mut c, mut x) = (Client::new(tx), Connection::default());
        (x.url, x.profile) = ("https://a.example".into(), "one".into());
        dial_client(&mut c, x.clone());
        (c.phase, x.profile) = (Phase::Lost, "two".into());
        dial_client(&mut c, x.clone());
        assert_eq!(c.profile(), "two");
        (c.phase, x.profile) = (Phase::Lost, String::new());
        dial_client(&mut c, x);
        assert_eq!(c.profile(), "default");
    }
    #[test]
    fn sanitize_error_message_runs_trailing_redact_and_preserves_json() {
        crate::install_test_guards();
        let (f, r) = (sanitize_error_message, "[redacted]");
        let sec = &["secret1234", "dact"][..];
        let pb = ["-----BEGIN ", "RSA PRIVATE KEY-----"].concat();
        let pem = format!("{pb}\\nMIIE\\n{}", pb.replace("BEGIN", "END"));
        let shapes = "sk-|proj-0123456789abcdef ghp_|0123456789abcdef github_|pat_0123456789_abcdef AK|IA0123456789ABCDEF xox|b-0123456789-abcd sk-\x1b[31m0123456789abcdef sk-\u{202e}0123456789abcdef AK\u{2066}IA0123456789ABCDEF\u{2069}";
        let mut all: Vec<String> = shapes.split(' ').map(|x| x.replace('|', "")).collect();
        all.push(pem.clone());
        let ok = |t: &String| f(&format!("e {t} o"), &[]) == "e [redacted] o";
        assert!(all.iter().all(ok));
        assert!(f("sec\x1b[31mret1234", sec) == r && f("sec\u{200b}ret1234", sec) == r);
        assert!(f("https://u:pw@h", &["https://h"]) == r && f("plain 42", &[]) == "plain 42");
        assert!(f(r#"{"cookie": "x","u":"a"}"#, &[]) == r#"{"cookie": "[redacted]","u":"a"}"#);
        let (sk, bd) = (&all[0], &all[6]);
        let j = format!(r#"{{"k":"{sk}","p":"{pem}","m":"t {bd}","e":"token=a\"q","ok":true}}"#);
        let p: serde_json::Value = serde_json::from_str(&f(&j, &[])).expect("valid json");
        assert!(p["k"] == r && p["p"] == r && p["ok"] == true && p["m"] == "t [redacted]");
        assert_eq!(p["e"], "token=[redacted]");
    }
}
