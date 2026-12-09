//! What the streamable-HTTP front end reads from an untrusted peer or an untrusted file: the
//! `Authorization` header value and the daemon's portfile. A presented token is the bearer part
//! and nothing else, only the daemon's own token matches, and a portfile that does not parse is
//! no portfile.
#![no_main]

use std::path::PathBuf;
use std::sync::OnceLock;

use basemind::comms::http_auth::{HttpToken, portfile_path, presented_token, read_portfile};
use libfuzzer_sys::fuzz_target;

fn token() -> &'static HttpToken {
    static TOKEN: OnceLock<HttpToken> = OnceLock::new();
    TOKEN.get_or_init(|| HttpToken::generate().expect("the OS has entropy"))
}

fn comms_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("basemind-fuzz-comms-portfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        dir
    })
}

fuzz_target!(|data: &[u8]| {
    if let Ok(header) = std::str::from_utf8(data) {
        if let Some(presented) = presented_token(Some(header)) {
            assert!(!presented.is_empty());
            assert_eq!(presented, presented.trim());
            assert_eq!(token().matches(&presented), presented == token().as_str());
        }
        assert_eq!(token().matches(header), header == token().as_str());
    }
    let own = format!("Bearer {}", token().as_str());
    assert_eq!(presented_token(Some(&own)).as_deref(), Some(token().as_str()));
    assert!(presented_token(None).is_none());

    std::fs::write(portfile_path(comms_dir()), data).expect("write the scratch portfile");
    if let Some(portfile) = read_portfile(comms_dir()) {
        assert!(
            portfile
                .token
                .as_deref()
                .is_none_or(|token| !token.is_empty() && token == token.trim())
        );
    }
});
