//! The `documents` sidecar: alef starts this executable and speaks basemind's component protocol to
//! it over stdio (ADR-0063, #855).

fn main() {
    if let Err(error) = basemind_component_documents::serve() {
        // Alef inherits stderr; a sidecar reports why it stopped and exits nonzero so the host
        // reaps it rather than keeping a broken connection.
        eprintln!("{error}");
        std::process::exit(1);
    }
}
