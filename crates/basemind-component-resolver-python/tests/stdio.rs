//! The component binary over real stdio: alef's handshake, then index and resolve frames.

use std::io::{BufReader, BufWriter, Write};
use std::process::{Command, Stdio};

use alef_component_runtime::stdio::{
    BinaryFrameKind, STDIO_BINARY_PROTOCOL_VERSION, StdioRequest, StdioResponse, decode_response_header,
    encode_call_header, read_binary_frame, read_frame, write_binary_frame, write_frame,
};
use basemind_component_protocol::sidecar::{CONTRACT, METHOD_CALL, pack_call};
use basemind_component_protocol::{
    ModuleBatch, ModuleIndex, ModuleItem, Request, Response, decode_response, encode_request,
};

/// A manifest whose identity the handshake repeats; the values only have to agree with themselves.
fn manifest() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let hash = |byte: &str| byte.repeat(32);
    format!(
        r#"{{
          "schema_version": 2,
          "abi_version": 1,
          "identity": {{
            "crate_name": "basemind-component-resolver-python",
            "component": "resolver-python",
            "version": "{version}",
            "target": "test",
            "feature_hash": "{}",
            "contract_hash": "{}"
          }},
          "provides": [{{
            "contract": "basemind",
            "interface_version": 1,
            "contract_hash": "{}",
            "implementation": "PythonResolver"
          }}],
          "features": [],
          "default_features": true,
          "library": {{ "file": "basemind-component-resolver-python", "sha256": "{}", "size": 1 }}
        }}"#,
        hash("aa"),
        hash("bb"),
        hash("bb"),
        hash("cc")
    )
}

struct Sidecar {
    child: std::process::Child,
    stdin: BufWriter<std::process::ChildStdin>,
    stdout: BufReader<std::process::ChildStdout>,
}

impl Sidecar {
    fn start() -> Self {
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let manifest_path = dir.path().join("component.json");
        std::fs::write(&manifest_path, manifest()).expect("manifest");
        // The child reads the manifest while it starts; the test process is short, so leaking the
        // guard keeps the path alive for its lifetime.
        std::mem::forget(dir);
        let mut child = Command::new(env!("CARGO_BIN_EXE_basemind-component-resolver-python"))
            .env("BASEMIND_COMPONENT_MANIFEST", &manifest_path)
            // alef's transport versions, not basemind's wire version: offering both negotiates the
            // binary framing, which the descriptor then repeats.
            .env("ALEF_STDIO_PROTOCOLS", "1,2")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn the component");
        let stdin = BufWriter::new(child.stdin.take().expect("stdin"));
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self { child, stdin, stdout }
    }

    /// alef's describe handshake, answered from the manifest beside the binary.
    fn describe(&mut self) -> serde_json::Value {
        let frame = serde_json::to_vec(&StdioRequest::Describe).expect("encode");
        write_frame(&mut self.stdin, &frame).expect("write describe");
        let answer = read_frame(&mut self.stdout).expect("read describe");
        let envelope: StdioResponse = serde_json::from_slice(&answer).expect("envelope");
        assert_eq!(envelope.status, 0, "describe failed");
        serde_json::from_slice(&envelope.payload).expect("descriptor")
    }

    fn call(&mut self, id: u64, request: &Request) -> Response {
        let header = encode_request(request).expect("encode request");
        let payload = pack_call(&header, &[]).expect("pack");
        let call_header = encode_call_header(CONTRACT, METHOD_CALL).expect("call header");
        write_binary_frame(&mut self.stdin, BinaryFrameKind::Call, id, &call_header, &payload).expect("write call");
        let answer = read_binary_frame(&mut self.stdout).expect("read answer");
        assert_eq!(answer.id, id);
        assert_eq!(answer.kind, BinaryFrameKind::Response);
        assert_eq!(decode_response_header(&answer.header).expect("status"), 0);
        decode_response(&answer.payload).expect("response")
    }
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        let _ = self.stdin.flush();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The whole session a host runs: describe, index the corpus, resolve a dotted import and a
/// submodule, and read both targets back.
#[test]
fn should_serve_index_and_resolve_over_stdio() {
    let mut sidecar = Sidecar::start();
    let descriptor = sidecar.describe();
    assert_eq!(descriptor["protocol_version"], STDIO_BINARY_PROTOCOL_VERSION);
    assert_eq!(descriptor["component_id"], "resolver-python");
    assert_eq!(descriptor["provides"][0]["contract"], CONTRACT);

    let indexed = sidecar.call(
        1,
        &Request::Index(ModuleIndex {
            files: ["app.py", "pkg/__init__.py", "pkg/mod.py", "pkg/views.py"]
                .iter()
                .map(|file| file.to_string())
                .collect(),
        }),
    );
    assert!(matches!(indexed, Response::Indexed));

    let resolved = sidecar.call(
        2,
        &Request::ResolveModule(ModuleBatch {
            config_id: 0,
            engine: "ty".to_string(),
            lookups: vec![
                ModuleItem {
                    importer: "app.py".to_string(),
                    specifier: "pkg.mod".to_string(),
                    imported: None,
                    submodule: false,
                    package: None,
                },
                ModuleItem {
                    importer: "pkg/__init__.py".to_string(),
                    specifier: ".".to_string(),
                    imported: Some("views".to_string()),
                    submodule: true,
                    package: Some("pkg/__init__.py".to_string()),
                },
            ],
        }),
    );
    let Response::Modules(result) = resolved else {
        panic!("a module answer");
    };
    assert_eq!(
        result.targets,
        [Some("pkg/mod.py".to_string()), Some("pkg/views.py".to_string())]
    );
    assert!(result.reads.contains(&"pkg/mod.py".to_string()), "{:?}", result.reads);
    assert!(
        result.reads.contains(&"pkg/__init__.py".to_string()),
        "{:?}",
        result.reads
    );
}
