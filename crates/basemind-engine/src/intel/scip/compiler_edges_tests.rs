use std::time::Duration;

use super::*;

struct Files {
    files: AHashMap<String, (String, Option<SystemTime>)>,
}

impl Files {
    fn new(files: &[(&str, &str)]) -> Self {
        Self {
            files: files
                .iter()
                .map(|(path, text)| ((*path).to_string(), ((*text).to_string(), None)))
                .collect(),
        }
    }

    fn modified(mut self, path: &str, at: SystemTime) -> Self {
        self.files.get_mut(path).expect("file").1 = Some(at);
        self
    }
}

impl SourceProvider for Files {
    fn language(&self, rel: &str) -> Option<String> {
        self.files.contains_key(rel).then(|| "haskell".to_string())
    }

    fn read(&self, rel: &str) -> Option<SourceFile> {
        let (text, modified) = self.files.get(rel)?;
        Some(SourceFile {
            bytes: text.clone().into_bytes(),
            modified: *modified,
        })
    }
}

fn site(path: &str, line: u32, column: u32) -> Site {
    Site {
        path: path.to_string(),
        line,
        column,
    }
}

fn edge(use_site: Site, def_site: Site) -> SiteEdge {
    SiteEdge { use_site, def_site }
}

fn row(use_start: u32, def_path: &str, def_start: u32) -> ScipEdgeRow {
    ScipEdgeRow {
        use_start,
        def_path: RelPath::from(def_path),
        def_start,
    }
}

const ROOT: &str = "/repo";

fn convert_with(
    sources: &Files,
    edges: &[SiteEdge],
    encoding: PositionEncoding,
    index_modified: Option<SystemTime>,
) -> Conversion {
    convert(Path::new(ROOT), edges, encoding, index_modified, sources)
}

#[test]
fn positions_become_byte_offsets_of_the_use_file_and_the_definition_file() {
    let sources = Files::new(&[("a.hs", "x = 1\nfoo = 2\n"), ("b.hs", "main = foo\n")]);
    let edges = [edge(site("b.hs", 1, 8), site("a.hs", 2, 1))];
    let conversion = convert_with(&sources, &edges, PositionEncoding::Utf8, None);
    assert_eq!(conversion.files.get("b.hs").expect("use file"), &[row(7, "a.hs", 6)]);
    assert_eq!(conversion.edges(), 1);
    assert_eq!(conversion.dropped, 0);
}

#[test]
fn a_character_column_is_counted_in_characters_not_bytes() {
    let sources = Files::new(&[("a.hs", "α = 1\n"), ("b.hs", "main = ('α', α)\n")]);
    let edges = [edge(site("b.hs", 1, 14), site("a.hs", 1, 1))];
    let characters = convert_with(&sources, &edges, PositionEncoding::Utf32, None);
    assert_eq!(characters.files.get("b.hs").expect("use file"), &[row(14, "a.hs", 0)]);
    let bytes = convert_with(&sources, &edges, PositionEncoding::Utf8, None);
    assert_eq!(bytes.files.get("b.hs").expect("use file"), &[row(13, "a.hs", 0)]);
}

#[test]
fn a_file_changed_after_the_index_was_built_contributes_no_edge() {
    let built = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
    let sources = Files::new(&[("a.hs", "foo = 2\n"), ("b.hs", "main = foo\n")])
        .modified("a.hs", built - Duration::from_secs(10))
        .modified("b.hs", built + Duration::from_secs(10));
    let edges = [edge(site("b.hs", 1, 8), site("a.hs", 1, 1))];
    let conversion = convert_with(&sources, &edges, PositionEncoding::Utf8, Some(built));
    assert!(conversion.files.is_empty());
    assert_eq!(conversion.stale_paths, ["b.hs"]);
    assert_eq!(conversion.dropped, 1);
}

#[test]
fn a_position_past_the_end_of_its_line_is_dropped() {
    let sources = Files::new(&[("a.hs", "foo = 2\n"), ("b.hs", "main = foo\n")]);
    let edges = [edge(site("b.hs", 1, 99), site("a.hs", 1, 1))];
    let conversion = convert_with(&sources, &edges, PositionEncoding::Utf8, None);
    assert!(conversion.files.is_empty());
    assert_eq!(conversion.dropped, 1);
}

#[test]
fn zero_based_positions_from_a_confused_producer_are_dropped() {
    let sources = Files::new(&[("a.hs", "foo = 2\n"), ("b.hs", "main = foo\n")]);
    let edges = [
        edge(site("b.hs", 0, 1), site("a.hs", 1, 1)),
        edge(site("b.hs", 1, 0), site("a.hs", 1, 1)),
    ];
    let conversion = convert_with(&sources, &edges, PositionEncoding::Utf8, None);
    assert!(conversion.files.is_empty());
    assert_eq!(conversion.dropped, 2);
}

#[test]
fn paths_outside_the_repository_or_not_indexed_are_dropped() {
    let sources = Files::new(&[("a.hs", "foo = 2\n"), ("b.hs", "main = foo\n")]);
    let target = site("a.hs", 1, 1);
    let edges = [
        edge(site("../b.hs", 1, 8), target.clone()),
        edge(site("/elsewhere/b.hs", 1, 8), target.clone()),
        edge(site("missing.hs", 1, 1), target.clone()),
        edge(site("b.hs", 1, 8), site("/repo/../a.hs", 1, 1)),
    ];
    let conversion = convert_with(&sources, &edges, PositionEncoding::Utf8, None);
    assert!(conversion.files.is_empty());
    assert_eq!(conversion.dropped, 4);
}

#[test]
fn an_absolute_path_inside_the_repository_is_made_relative() {
    let sources = Files::new(&[("src/a.hs", "foo = 2\n"), ("src/b.hs", "main = foo\n")]);
    let edges = [edge(site("/repo/src/b.hs", 1, 8), site("/repo/src/a.hs", 1, 1))];
    let conversion = convert_with(&sources, &edges, PositionEncoding::Utf8, None);
    assert_eq!(
        conversion.files.get("src/b.hs").expect("use file"),
        &[row(7, "src/a.hs", 0)]
    );
}

#[test]
fn repeated_edges_collapse_and_a_use_at_its_own_definition_is_not_an_edge() {
    let sources = Files::new(&[("a.hs", "foo = foo\n")]);
    let edges = [
        edge(site("a.hs", 1, 7), site("a.hs", 1, 1)),
        edge(site("a.hs", 1, 7), site("a.hs", 1, 1)),
        edge(site("a.hs", 1, 1), site("a.hs", 1, 1)),
    ];
    let conversion = convert_with(&sources, &edges, PositionEncoding::Utf8, None);
    assert_eq!(conversion.files.get("a.hs").expect("file"), &[row(6, "a.hs", 0)]);
    assert_eq!(conversion.dropped, 0);
}
