//! Reads the proxy setting of macOS and Windows for `wings_protocol::net_proxy`.
//!
//! Other systems have none here; there the environment decides.

use wings_protocol::net_proxy::SystemProxy;
#[cfg(any(target_os = "macos", windows, test))]
use wings_protocol::net_proxy::{Proxy, ProxyKind};

/// The setting at this moment. Nothing is set when it cannot be read.
pub fn read() -> SystemProxy {
    #[cfg(target_os = "macos")]
    {
        // Prints the merged setting of the network in use, without passwords.
        let out = std::process::Command::new("/usr/sbin/scutil")
            .arg("--proxy")
            .stdin(std::process::Stdio::null())
            .output();
        out.map(|out| from_scutil(&String::from_utf8_lossy(&out.stdout)))
            .unwrap_or_default()
    }
    #[cfg(windows)]
    {
        windows_setting::read()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        SystemProxy::default()
    }
}

/// Reads what `scutil --proxy` prints.
#[cfg(any(target_os = "macos", test))]
fn from_scutil(text: &str) -> SystemProxy {
    let mut found = SystemProxy::default();
    let mut top = std::collections::HashMap::new();
    let (mut depth, mut in_exceptions) = (0, false);
    for line in text.lines().map(str::trim) {
        if line == "}" {
            depth -= 1;
            in_exceptions = false;
            continue;
        }
        let (key, value) = line.split_once(" : ").unwrap_or(("", line));
        if value.ends_with('{') {
            depth += 1;
            in_exceptions = depth == 2 && key == "ExceptionsList";
        } else if in_exceptions {
            found.bypass.push(value.to_owned());
        } else if depth == 1 {
            // Deeper ones belong to a single network interface.
            top.insert(key, value);
        }
    }
    let on = |key: &str| top.get(key) == Some(&"1");
    let proxy = |name: &str, kind| {
        let host = top.get(format!("{name}Proxy").as_str())?;
        let port = top.get(format!("{name}Port").as_str());
        let address = port.map_or_else(|| (*host).to_owned(), |port| format!("{host}:{port}"));
        Proxy::parse(&address, kind).filter(|_| on(&format!("{name}Enable")))
    };
    found.http = proxy("HTTP", ProxyKind::Http);
    found.https = proxy("HTTPS", ProxyKind::Http);
    found.socks = proxy("SOCKS", ProxyKind::Socks5);
    found.bypass_simple = on("ExcludeSimpleHostnames");
    found.script = on("ProxyAutoConfigEnable") || on("ProxyAutoDiscoveryEnable");
    found
}

/// Reads the values Windows keeps under `Internet Settings`.
#[cfg(any(windows, test))]
fn from_windows(enabled: bool, server: &str, skip: &str, script: &str) -> SystemProxy {
    let mut found = SystemProxy {
        script: !script.trim().is_empty(),
        ..SystemProxy::default()
    };
    if !enabled {
        return found;
    }
    for part in server.split([';', ' ']).filter(|p| !p.is_empty()) {
        match part.split_once('=') {
            Some(("http", at)) => found.http = Proxy::parse(at, ProxyKind::Http),
            Some(("https", at)) => found.https = Proxy::parse(at, ProxyKind::Http),
            Some(("socks", at)) => found.socks = Proxy::parse(at, ProxyKind::Socks5),
            Some(_) => {}
            None => {
                found.http = Proxy::parse(part, ProxyKind::Http);
                found.https.clone_from(&found.http);
            }
        }
    }
    let skip = skip.split([';', ',', ' ']).map(str::trim);
    found.bypass = skip.filter(|s| !s.is_empty()).map(str::to_owned).collect();
    found
}

#[cfg(windows)]
mod windows_setting {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::{HSTRING, w};

    use super::SystemProxy;

    /// Enough for every list of exceptions a person or a policy would write.
    const MAX_CHARS: usize = 16 * 1024;

    fn text(name: &str) -> String {
        let mut buf = vec![0u16; MAX_CHARS];
        let mut bytes = u32::try_from(buf.len() * 2).unwrap_or(0);
        let name = HSTRING::from(name);
        // SAFETY: `bytes` is the size of `buf`, which lives through the call; Windows writes at
        // most that much and reports how much it wrote.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings"),
                &name,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&raw mut bytes),
            )
        };
        if status != ERROR_SUCCESS {
            return String::new();
        }
        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn enabled() -> bool {
        let (mut value, mut bytes) = (0u32, 4u32);
        // SAFETY: `value` is a live, aligned `u32` and `bytes` is its size.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings"),
                w!("ProxyEnable"),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut value).cast()),
                Some(&raw mut bytes),
            )
        };
        status == ERROR_SUCCESS && value != 0
    }

    pub(super) fn read() -> SystemProxy {
        super::from_windows(
            enabled(),
            &text("ProxyServer"),
            &text("ProxyOverride"),
            &text("AutoConfigURL"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(at: &str) -> Option<Proxy> {
        Proxy::parse(at, ProxyKind::Http)
    }

    #[test]
    fn the_macos_setting_is_read_without_the_part_of_one_interface() {
        let found = from_scutil(
            "<dictionary> {\n  ExceptionsList : <array> {\n    0 : *.local\n    1 : 169.254/16\n  }\n  \
             ExcludeSimpleHostnames : 1\n  HTTPEnable : 0\n  HTTPPort : 8080\n  HTTPProxy : off.example.test\n  \
             HTTPSEnable : 1\n  HTTPSPort : 3128\n  HTTPSProxy : proxy.example.test\n  SOCKSEnable : 1\n  \
             SOCKSPort : 1081\n  SOCKSProxy : socks.example.test\n  __SCOPED__ : <dictionary> {\n    en0 : <dictionary> {\n      \
             HTTPSPort : 9\n      ProxyAutoConfigEnable : 1\n    }\n  }\n}\n",
        );
        assert_eq!(found.http, None);
        assert_eq!(found.https, http("proxy.example.test:3128"));
        let socks = Proxy::parse("socks.example.test:1081", ProxyKind::Socks5);
        assert_eq!(found.socks, socks);
        assert_eq!(found.bypass, ["*.local", "169.254/16"]);
        assert!(found.bypass_simple && !found.script);
        assert!(from_scutil("<dictionary> {\n  ProxyAutoConfigEnable : 1\n}").script);
        assert_eq!(from_scutil(""), SystemProxy::default());
    }

    #[test]
    fn the_windows_setting_is_read_for_one_proxy_and_for_one_per_kind() {
        let one = from_windows(true, "proxy.example.test:8080", "*.corp.test;<local>", "");
        assert_eq!(one.https, http("proxy.example.test:8080"));
        assert_eq!(one.http, one.https);
        assert_eq!(one.bypass, ["*.corp.test", "<local>"]);
        let each = from_windows(true, "http=a.test:1;https=b.test:2;socks=c.test:3", "", "");
        assert_eq!(
            (each.http, each.https),
            (http("a.test:1"), http("b.test:2"))
        );
        assert_eq!(each.socks, Proxy::parse("c.test:3", ProxyKind::Socks5));
        let off = from_windows(false, "a.test:1", "", "http://wpad.example.test/proxy.pac");
        assert!(off.https.is_none() && off.script);
    }
}
