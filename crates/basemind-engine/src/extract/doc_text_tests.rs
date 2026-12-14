use super::*;

fn decode_entities(text: &str) -> Cow<'_, str> {
    decode_entities_where(text, false)
}

#[test]
fn prose_entities_are_decoded_once() {
    assert_eq!(decode_entities("R&amp;D and a &lt;b&gt; tag"), "R&D and a <b> tag");
    assert_eq!(decode_entities("&amp;lt; stays one level"), "&lt; stays one level");
    assert_eq!(decode_entities("&#65;&#x42;&nbsp;x\u{a0}y\u{ad}z"), "AB x yz");
    assert_eq!(decode_entities("a & b; &unknown; &"), "a & b; &unknown; &");
}

#[test]
fn markdown_escapes_in_prose_are_read_as_their_character() {
    assert_eq!(
        decode_entities("the R\\&D group and a \\*star\\*"),
        "the R&D group and a *star*"
    );
    assert_eq!(decode_entities("a path C:\\dir stays"), "a path C:\\dir stays");
    assert_eq!(
        decode_entities("`a\\&b` and\n```\nre\\.x\n```\n"),
        "`a\\&b` and\n```\nre\\.x\n```\n"
    );
    assert_eq!(
        decode_entities_where("```\nre\\.x &gt;\n```\n", true),
        "```\nre\\.x >\n```\n"
    );
}

#[test]
fn text_without_entities_is_borrowed() {
    assert!(matches!(decode_entities("plain text"), Cow::Borrowed(_)));
    assert!(matches!(decode_entities("a & b"), Cow::Borrowed(_)));
}

#[test]
fn code_keeps_its_entities() {
    let text = "R&amp;D\n```html\n<p>&amp;</p>\n```\n    &lt;indented&gt;\nuse `&amp;` here, not &amp;\n";
    assert_eq!(
        decode_entities(text),
        "R&D\n```html\n<p>&amp;</p>\n```\n    &lt;indented&gt;\nuse `&amp;` here, not &\n"
    );
}

#[test]
fn fenced_blocks_are_found_with_their_opening_line() {
    let content = "intro\n```mermaid\nA --> B\nB --> C\n```\nafter\n~~~\nopen\n";
    let blocks = fenced_blocks(content);
    let open = content.find("```mermaid").unwrap();
    let close = content.find("after").unwrap();
    assert_eq!(blocks[0], (open, open + "```mermaid\n".len(), close));
    let tilde = content.find("~~~").unwrap();
    assert_eq!(blocks[1], (tilde, tilde + 4, content.len()));
}

#[test]
fn a_start_inside_a_block_the_previous_chunk_closed_moves_past_it() {
    let content = "intro\n```mermaid\nA --> B\nB --> C\n```\nafter the diagram\n";
    let blocks = fenced_blocks(content);
    let start = content.find("B --> C").unwrap();
    let close = content.find("after").unwrap();
    assert_eq!(snap_start(content, &blocks, start, close + 3), (close, None));
}

#[test]
fn a_start_inside_a_block_that_runs_on_reopens_it() {
    let content = "intro\n```mermaid\nA --> B\nB --> C\nC --> D\n```\n";
    let blocks = fenced_blocks(content);
    let start = content.find("B --> C").unwrap();
    let previous_end = content.find("C --> D").unwrap();
    assert_eq!(
        snap_start(content, &blocks, start, previous_end),
        (start, Some("```mermaid"))
    );
}

#[test]
fn an_overlap_start_moves_to_the_next_line_or_word() {
    let content = "first line of prose\nsecond line here\n";
    let blocks = fenced_blocks(content);
    let mid_word = content.find("ine of").unwrap();
    assert_eq!(
        snap_start(content, &blocks, mid_word, content.len()),
        (content.find("second").unwrap(), None)
    );
    let one_line = "alpha beta gamma delta";
    let start = one_line.find("eta").unwrap();
    assert_eq!(
        snap_start(one_line, &[], start, one_line.len()),
        (one_line.find("gamma").unwrap(), None)
    );
    // Outside the overlap nothing moves: that text is in no other chunk.
    assert_eq!(snap_start(one_line, &[], start, start), (start, None));
}

#[test]
fn chunks_cite_the_source_lines_they_came_from() {
    let source = "# Title\n\nFirst paragraph line one.\nline two.\n\n## Next\n\nSecond paragraph.\n";
    let lines = source_lines(
        source,
        [
            "Title\n\nFirst paragraph line one.\nline two.",
            "Next\n\nSecond paragraph.",
        ],
    );
    assert_eq!(lines, vec![Some((1, 4)), Some((6, 8))]);
    assert_eq!(source_lines(source, ["not in the source"]), vec![None]);
}

#[test]
fn a_reflowed_source_is_found_by_its_collapsed_whitespace() {
    // The extractor joined every line of the log into one: each chunk is found all the same.
    let source: String = (0..2_000)
        .map(|i| format!("2021-01-27 host svc[{i}]: event ok\n"))
        .collect();
    let content = source.replace('\n', " ");
    let chunks: Vec<&str> = content
        .as_bytes()
        .chunks(1000)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    let lines = source_lines(&source, chunks.iter().copied());
    assert!(lines.iter().all(Option::is_some), "{lines:?}");
    assert_eq!(lines[0].unwrap().0, 1);
    assert_eq!(lines.last().unwrap().unwrap().1, 2_000);
}

#[test]
fn a_source_none_of_whose_lines_are_found_is_searched_in_linear_time() {
    let source: String = (0..20_000)
        .map(|i| format!("2021-01-27 host svc[{i}]: event ok\n"))
        .collect();
    let content = source.replace('\n', " ").to_uppercase();
    let chunks: Vec<&str> = content
        .as_bytes()
        .chunks(1000)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    let (lines, searched) = source_lines_counted(&source, chunks.iter().copied());
    assert!(lines.iter().all(Option::is_none));
    let per_chunk = 2 * LOOKUP_LINES * (8 * 1000 + 4096);
    let bound = (SOURCE_LINES_SPILL_FACTOR + 1) * source.len() + chunks.len() * per_chunk;
    assert!(
        searched <= bound,
        "searched {searched} bytes of a {} byte source for {} chunks",
        source.len(),
        chunks.len()
    );
}

/// What xberg's Markdown rendering does to a source: soft-wrapped paragraphs joined into one line,
/// `*` bullets written as `-`, entities decoded, table cells re-padded.
#[test]
fn markdown_chunks_rewritten_by_the_extractor_still_cite_their_lines() {
    let source = "# Mirelle-1 Power Budget\n\nMirelle-1 is a six-unit CubeSat that images coastal lagoons. This\n\
                  document sets out how much power it generates.\n\n## Solar array\n\nFour panels and two wings\n\
                  carry efficient cells. The array produces up to\n21.4 W at beginning of life.\n\n## Battery\n\n\
                  * Heater keeps the pack above 5 degrees\n* Pack: four lithium-ion cells (R&amp;D spec)\n\n\
                  | Mode | Power |\n|------|-------|\n| Safe   | 3.1 W |\n| Imaging | 14.6 W |\n";
    let chunks = [
        "# Mirelle-1 Power Budget\n\nMirelle-1 is a six-unit CubeSat that images coastal lagoons. This document sets out how much power it generates.\n\n## Solar array\n\nFour panels and two wings carry efficient cells. The array produces up to 21.4 W at beginning of life.",
        "efficient cells. The array produces up to 21.4 W at beginning of life.\n\n## Battery\n\n- Heater keeps the pack above 5 degrees\n- Pack: four lithium-ion cells (R&D spec)",
        "| Mode | Power |\n| --- | --- |\n| Safe | 3.1 W |\n| Imaging | 14.6 W |",
    ];
    let lines = source_lines(source, chunks);
    assert_eq!(lines, vec![Some((1, 10)), Some((9, 15)), Some((17, 20))]);
}

#[test]
fn a_chunk_past_a_large_stripped_region_still_finds_its_line() {
    let filler = "x".repeat(200_000);
    let source = format!("first line here\n<!--\n{filler}\n-->\nlast line here\n");
    let lines = source_lines(&source, ["first line here", "last line here"]);
    assert_eq!(lines, vec![Some((1, 1)), Some((5, 5))]);
}

#[test]
fn an_embedder_that_fails_leaves_the_chunks_without_vectors() {
    let inputs = vec!["a".to_string(), "b".to_string()];
    let mut chunks = vec![super::super::DocChunk::default(), super::super::DocChunk::default()];
    let failed = embed_chunks(&inputs, &mut chunks, |_| {
        Err("loading dense embedder: offline".to_string())
    });
    assert_eq!(failed, Err("loading dense embedder: offline".to_string()));
    assert!(chunks.iter().all(|c| c.embedding.is_empty()));
    let short = embed_chunks(&inputs, &mut chunks, |_| Ok((2, vec![vec![1.0, 0.0]])));
    assert!(short.is_err());
    assert!(
        chunks.iter().all(|c| c.embedding.is_empty()),
        "a short answer sets no vector"
    );
    assert_eq!(
        embed_chunks(&inputs, &mut chunks, |_| Ok((2, vec![vec![1.0, 0.0]; 2]))),
        Ok(2)
    );
    assert!(chunks.iter().all(|c| c.embedding.len() == 2));
}

fn input_at(content: &str, text: &str) -> ChunkInput<'static> {
    let start = content.find(text).expect("text in content");
    ChunkInput {
        text: text.to_string(),
        byte_start: start,
        byte_end: start + text.len(),
        kind: String::new(),
        pages: None,
        section: Vec::new(),
        heading_context: None,
    }
}

#[test]
fn build_chunks_byte_span_slices_source_text_for_markdown() {
    let source = "# Title\n\nSome *emphasis* &amp; an entity, a [link](https://example.com) and a\nwrapped\nparagraph \
                  about running the tests.\n\n## Running tests\n\nRun the test suite with the runner.\n";
    let content = "# Title\n\nSome emphasis & an entity, a link and a wrapped paragraph about running the tests.\n\n\
                   ## Running tests\n\nRun the test suite with the runner.\n";
    let second = "## Running tests\n\nRun the test suite with the runner.";
    let inputs = vec![input_at(content, "# Title"), input_at(content, second)];
    let (chunks, _) = build_chunks(
        content,
        "text/markdown",
        Some(source),
        inputs,
        false,
        &ChunkBudget::unbounded(),
    )
    .unwrap();
    let slice = |chunk: &super::super::DocChunk| &source[chunk.byte_start as usize..chunk.byte_end as usize];
    assert_eq!(slice(&chunks[0]), "# Title");
    assert_eq!(slice(&chunks[1]), second);
    assert_eq!(chunks[1].line_start, Some(7));
    assert_eq!(chunks[1].line_end, Some(9));
}

#[test]
fn a_source_the_extractor_left_alone_keeps_its_offsets() {
    let source = "alpha line\nbeta line\ngamma line\n";
    let inputs = vec![input_at(source, "beta line")];
    let (chunks, _) = build_chunks(
        source,
        "text/plain",
        Some(source),
        inputs,
        false,
        &ChunkBudget::unbounded(),
    )
    .unwrap();
    assert_eq!((chunks[0].byte_start, chunks[0].byte_end), (11, 20));
}

/// `snap_start` finds the fenced block holding a start by search; it must agree with a walk over every
/// block, for every start of a document holding many blocks.
#[test]
fn snap_start_finds_the_same_block_as_a_walk_over_all_of_them() {
    let content: String = (0..40)
        .map(|i| format!("prose line {i}\n```rust\nlet a = {i};\nlet b = {i};\n```\n"))
        .collect();
    let blocks = fenced_blocks(&content);
    assert_eq!(blocks.len(), 40);
    for start in 0..=content.len() {
        let walked = blocks
            .iter()
            .find(|(open_start, open_end, close_end)| *open_start < start && start < *close_end && start >= *open_end);
        let previous_end = start.saturating_sub(5);
        let (snapped, opener) = snap_start(&content, &blocks, start, previous_end);
        if let Some(&(open_start, open_end, close_end)) = walked {
            match opener {
                Some(opener) => assert_eq!(opener, content[open_start..open_end].trim_end_matches(['\n', '\r'])),
                None => assert_eq!(snapped, close_end.min(content.len())),
            }
        } else {
            assert!(opener.is_none(), "no block holds {start}");
        }
    }
}

/// The whole-line span of a collapsed range, found by scanning the source for line breaks.
fn scanned_span(source: &str, collapsed: &Collapsed, first: usize, last: usize) -> (usize, usize) {
    let bytes = source.as_bytes();
    let origin = |at: usize| collapsed.origin.get(at).map_or(bytes.len(), |&offset| offset as usize);
    let from = origin(first).min(bytes.len());
    let from = bytes[..from].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let at = origin(last).min(bytes.len());
    let to = bytes[at..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |i| at + i);
    let to = if to > from && bytes[to - 1] == b'\r' {
        to - 1
    } else {
        to
    };
    (from, to)
}

#[test]
fn source_span_matches_a_scan_for_line_breaks_at_every_offset() {
    for source in [
        "",
        "one line only",
        "a\nb\n\nc  \n d\r\ne\n",
        "\n\n x \n\n",
        "trailing newline\n",
    ] {
        let collapsed = Collapsed::of(source);
        for first in 0..=collapsed.text.len() {
            for last in first..=collapsed.text.len() {
                assert_eq!(
                    collapsed.source_span(source.as_bytes(), first, last),
                    scanned_span(source, &collapsed, first, last),
                    "{source:?} {first}..{last}"
                );
            }
        }
    }
}

#[test]
fn locating_chunks_of_a_long_single_line_source_stays_linear() {
    let source = "word ".repeat(200_000);
    let chunks: Vec<&str> = (0..source.len() / 1000)
        .map(|i| &source[i * 1000..(i + 1) * 1000])
        .collect();
    let started = std::time::Instant::now();
    let (located, _) = locate_chunks(&source, chunks.iter().copied(), &ChunkBudget::unbounded()).unwrap();
    assert_eq!(located.len(), chunks.len());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "locating {} chunks took {:?}",
        chunks.len(),
        started.elapsed()
    );
}

#[test]
fn building_chunks_past_the_time_budget_is_a_document_timeout() {
    let source = "alpha line\nbeta line\n";
    let spent = ChunkBudget::new(std::time::Duration::ZERO);
    let error = build_chunks(
        source,
        "text/plain",
        Some(source),
        vec![input_at(source, "beta line")],
        false,
        &spent,
    )
    .unwrap_err();
    assert!(
        matches!(error, super::super::ExtractError::DocTimeout(d) if d.is_zero()),
        "{error:?}"
    );
}

#[test]
fn locating_chunks_past_the_time_budget_is_a_document_timeout() {
    let spent = ChunkBudget::new(std::time::Duration::ZERO);
    let error = locate_chunks("alpha line\n", ["alpha line"], &spent).unwrap_err();
    assert!(matches!(error, super::super::ExtractError::DocTimeout(_)), "{error:?}");
}

/// A `semantic` component stand-in: it answers every text with a vector of `dim` ones and records
/// the batches it was asked.
struct FakeComponent {
    dim: usize,
    seen: std::sync::Mutex<Vec<(String, usize)>>,
}

impl crate::embed_seam::Embedder for FakeComponent {
    fn embed_batch(&self, model: &str, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        self.seen.lock().unwrap().push((model.to_string(), texts.len()));
        Ok(texts.iter().map(|_| vec![1.0; self.dim]).collect())
    }
}

#[test]
fn a_component_embeds_a_document_batch_before_the_in_process_model() {
    let preset = "fast";
    let dim = usize::from(crate::embed_presets::preset_dimension(preset).expect("the fast preset exists"));
    let component = std::sync::Arc::new(FakeComponent {
        dim,
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let embedder: std::sync::Arc<dyn crate::embed_seam::Embedder> = component.clone();
    let (answered, vectors) = embed_document_inputs(
        preset,
        1,
        8,
        crate::config::OnnxProvider::Cpu,
        Some(&embedder),
        &["one", "two"],
    )
    .expect("the component answers");
    assert_eq!(usize::from(answered), dim);
    assert_eq!(vectors.len(), 2);
    assert!(vectors.iter().all(|vector| vector.len() == dim));
    assert_eq!(*component.seen.lock().unwrap(), vec![(preset.to_string(), 2)]);
}

#[test]
fn a_component_answer_outside_the_presets_shape_is_refused() {
    let preset = "fast";
    let dim = usize::from(crate::embed_presets::preset_dimension(preset).expect("the fast preset exists"));
    // One text, two vectors: the batch's answer is not one per text.
    assert!(checked_component_vectors(preset, 1, vec![vec![0.0; dim], vec![0.0; dim]]).is_none());
    // Vectors of another model's width never reach a document blob.
    assert!(checked_component_vectors(preset, 1, vec![vec![0.0; dim + 1]]).is_none());
    // Vectors that disagree with each other are refused too.
    assert!(checked_component_vectors(preset, 2, vec![vec![0.0; dim], vec![0.0; dim - 1]]).is_none());
    let (answered, vectors) =
        checked_component_vectors(preset, 1, vec![vec![0.5; dim]]).expect("a matching answer is kept");
    assert_eq!(usize::from(answered), dim);
    assert_eq!(vectors, vec![vec![0.5; dim]]);
}
#[test]
fn a_component_answers_the_readiness_probe_without_a_model() {
    let preset = "fast";
    let dim = usize::from(crate::embed_presets::preset_dimension(preset).expect("the fast preset exists"));
    let component = std::sync::Arc::new(FakeComponent {
        dim,
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let embedder: std::sync::Arc<dyn crate::embed_seam::Embedder> = component.clone();
    assert!(document_embedder_ready(
        preset,
        1,
        8,
        crate::config::OnnxProvider::Cpu,
        Some(&embedder)
    ));
    assert_eq!(*component.seen.lock().unwrap(), vec![(preset.to_string(), 1)]);
}
