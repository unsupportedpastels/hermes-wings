//! Serves a built web app the way the pages of the app get it, until stdin closes. For timing.

use std::io::Read as _;
use std::path::PathBuf;

use wings_webview::embed::server::PortalLoopbackServer;

fn main() {
    let Some(root) = std::env::args_os().nth(1) else {
        eprintln!("usage: serve_webapp <dist-webapp>");
        std::process::exit(2);
    };
    match PortalLoopbackServer::start(PathBuf::from(root)) {
        Ok(server) => {
            println!("{}", server.origin().unwrap_or_default());
            let _ = std::io::stdin().read(&mut [0]);
        }
        Err(e) => {
            eprintln!("cannot serve: {e}");
            std::process::exit(1);
        }
    }
}
