//! Structure-aware inputs for the document-lane fuzz targets.
//!
//! A raw-byte mutator almost never gets past a zip central directory or a PDF cross-reference table,
//! so the targets start from a valid seed of a chosen format and apply a short list of structural
//! mutations to it: byte flips, truncation, duplicated chunks, zip-directory edits, long runs of one
//! byte and deeply nested tags. Real files are added to the corpus by `seed.sh`.

use arbitrary::{Arbitrary, Result, Unstructured};

/// The largest input a target builds, so one iteration stays within the memory and time limits.
pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;

/// The document formats the lane routes to xberg.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Arbitrary)]
pub enum Format {
    Pdf,
    Docx,
    Xlsx,
    Pptx,
    Html,
    Eml,
    Msg,
    Rtf,
    Epub,
    Csv,
    Md,
    Ipynb,
    Png,
    Jpeg,
    Plain,
}

impl Format {
    /// Every format, in the order the fuzz input's format byte indexes them.
    pub const ALL: [Self; 15] = [
        Self::Pdf,
        Self::Docx,
        Self::Xlsx,
        Self::Pptx,
        Self::Html,
        Self::Eml,
        Self::Msg,
        Self::Rtf,
        Self::Epub,
        Self::Csv,
        Self::Md,
        Self::Ipynb,
        Self::Png,
        Self::Jpeg,
        Self::Plain,
    ];

    /// The file extension the scan detects the format from.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
            Self::Pptx => "pptx",
            Self::Html => "html",
            Self::Eml => "eml",
            Self::Msg => "msg",
            Self::Rtf => "rtf",
            Self::Epub => "epub",
            Self::Csv => "csv",
            Self::Md => "md",
            Self::Ipynb => "ipynb",
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Plain => "txt",
        }
    }

    /// The MIME type of the format, as the scan detects it from the extension.
    pub fn mime(self) -> &'static str {
        match self {
            Self::Pdf => "application/pdf",
            Self::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Self::Xlsx => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            Self::Pptx => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            Self::Html => "text/html",
            Self::Eml => "message/rfc822",
            Self::Msg => "application/vnd.ms-outlook",
            Self::Rtf => "application/rtf",
            Self::Epub => "application/epub+zip",
            Self::Csv => "text/csv",
            Self::Md => "text/markdown",
            Self::Ipynb => "application/x-ipynb+json",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Plain => "text/plain",
        }
    }

    /// A small valid document of the format.
    pub fn seed(self) -> Vec<u8> {
        match self {
            Self::Pdf => pdf_seed(),
            Self::Docx => docx_seed(),
            Self::Xlsx => xlsx_seed(),
            Self::Pptx => pptx_seed(),
            Self::Epub => epub_seed(),
            Self::Html => b"<html><head><title>Fuzz</title></head><body><h1>Heading</h1><p>Hello <b>world</b>.</p>\
                <table><tr><th>a</th><th>b</th></tr><tr><td>1</td><td>2</td></tr></table></body></html>"
                .to_vec(),
            Self::Eml => b"From: a@example.com\r\nTo: b@example.com\r\nSubject: Fuzz\r\nDate: Mon, 1 Jan 2024 10:00:00 +0000\r\n\
                MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello from the fuzzer.\r\n"
                .to_vec(),
            Self::Msg => {
                let mut ole = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
                ole.resize(1024, 0);
                ole
            }
            Self::Rtf => br"{\rtf1\ansi\deff0{\fonttbl{\f0 Arial;}}\f0\fs24 Hello \b world\b0 .\par}".to_vec(),
            Self::Csv => b"name,qty,note\nwidget,3,\"a, quoted\"\ngadget,5,plain\n".to_vec(),
            Self::Md => b"# Title\n\nSome *prose* with a [link](https://example.com).\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n"
                .to_vec(),
            Self::Ipynb => br##"{"nbformat":4,"nbformat_minor":5,"metadata":{},"cells":[{"cell_type":"markdown","id":"a","metadata":{},"source":["# Heading"]},{"cell_type":"code","id":"b","metadata":{},"execution_count":1,"outputs":[],"source":["print(1)"]}]}"##
                .to_vec(),
            Self::Png => png_seed(),
            Self::Jpeg => vec![
                0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, 0xFF, 0xC0, 0, 11, 8, 0,
                1, 0, 1, 1, 1, 0x11, 0, 0xFF, 0xD9,
            ],
            Self::Plain => b"A short plain text document.\nIt has two lines.\n".to_vec(),
        }
    }

    /// Whether the format is a zip container.
    pub fn is_zip(self) -> bool {
        matches!(self, Self::Docx | Self::Xlsx | Self::Pptx | Self::Epub)
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// A zip of stored (uncompressed) entries, with a central directory the mutations can edit.
pub fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let size = (data.len() as u32).to_le_bytes();
        let name_len = (name.len() as u16).to_le_bytes();
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&[0; 6]);
        out.extend_from_slice(&0x21u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size);
        out.extend_from_slice(&size);
        out.extend_from_slice(&name_len);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&[0; 6]);
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size);
        central.extend_from_slice(&size);
        central.extend_from_slice(&name_len);
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

const XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;

fn ooxml_package(main_part: &str, main_type: &str, parts: &[(&str, String)]) -> Vec<u8> {
    let content_types = format!(
        r#"{XML}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/{main_part}" ContentType="{main_type}"/></Types>"#
    );
    let rels = format!(
        r#"{XML}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="{main_part}"/></Relationships>"#
    );
    let mut entries: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
    ];
    entries.extend(parts.iter().map(|(name, body)| (*name, body.as_bytes())));
    zip(&entries)
}

fn docx_seed() -> Vec<u8> {
    let body = format!(
        r#"{XML}<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello from a docx.</w:t></w:r></w:p></w:body></w:document>"#
    );
    ooxml_package(
        "word/document.xml",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
        &[("word/document.xml", body)],
    )
}

fn xlsx_seed() -> Vec<u8> {
    let workbook = format!(
        r#"{XML}<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#
    );
    let rels = format!(
        r#"{XML}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#
    );
    let sheet = format!(
        r#"{XML}<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>cell</t></is></c><c r="B1"><v>42</v></c></row></sheetData></worksheet>"#
    );
    ooxml_package(
        "xl/workbook.xml",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
        &[
            ("xl/workbook.xml", workbook),
            ("xl/_rels/workbook.xml.rels", rels),
            ("xl/worksheets/sheet1.xml", sheet),
        ],
    )
}

fn pptx_seed() -> Vec<u8> {
    let presentation = format!(
        r#"{XML}<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#
    );
    let rels = format!(
        r#"{XML}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#
    );
    let slide = format!(
        r#"{XML}<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Slide text</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
    );
    ooxml_package(
        "ppt/presentation.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml",
        &[
            ("ppt/presentation.xml", presentation),
            ("ppt/_rels/presentation.xml.rels", rels),
            ("ppt/slides/slide1.xml", slide),
        ],
    )
}

fn epub_seed() -> Vec<u8> {
    let container = format!(
        r#"{XML}<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#
    );
    let opf = format!(
        r#"{XML}<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="id">fuzz</dc:identifier><dc:title>Fuzz</dc:title><dc:language>en</dc:language></metadata><manifest><item id="c1" href="chapter1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#
    );
    let chapter = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter</h1><p>Text.</p></body></html>"#;
    zip(&[
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", container.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/chapter1.xhtml", chapter.as_bytes()),
    ])
}

fn pdf_seed() -> Vec<u8> {
    let stream = "BT /F1 12 Tf 72 720 Td (Hello from a PDF) Tj ET";
    let objects = [
        "<</Type/Catalog/Pages 2 0 R>>".to_string(),
        "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
        "<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>".to_string(),
        format!("<</Length {}>>\nstream\n{stream}\nendstream", stream.len()),
        "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref_at = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{xref_at}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn png_seed() -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend_from_slice(&1u32.to_be_bytes());
    header.extend_from_slice(&1u32.to_be_bytes());
    header.extend_from_slice(&[8, 0, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    let scanline = [0u8, 0x7f];
    let mut zlib = vec![0x78, 0x01, 0x01, 0x02, 0x00, 0xfd, 0xff];
    zlib.extend_from_slice(&scanline);
    zlib.extend_from_slice(&adler32(&scanline).to_be_bytes());
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// How long a run a mutation inserts.
#[derive(Debug, Clone, Copy, Arbitrary)]
pub enum RunLength {
    Tiny,
    Small,
    Medium,
    Large,
}

impl RunLength {
    fn bytes(self) -> usize {
        match self {
            Self::Tiny => 64,
            Self::Small => 4 * 1024,
            Self::Medium => 256 * 1024,
            Self::Large => 2 * 1024 * 1024,
        }
    }
}

/// How deep nested tags go.
#[derive(Debug, Clone, Copy, Arbitrary)]
pub enum Depth {
    Shallow,
    Deep,
    PastLimit,
    Absurd,
}

impl Depth {
    fn levels(self) -> usize {
        match self {
            Self::Shallow => 100,
            Self::Deep => 1_000,
            Self::PastLimit => 5_000,
            Self::Absurd => 50_000,
        }
    }
}

/// A field of the zip central directory or end record a mutation overwrites.
#[derive(Debug, Clone, Copy, Arbitrary)]
pub enum ZipField {
    EntryCount,
    DirectoryOffset,
    DirectorySize,
    Method,
    Crc,
    CompressedSize,
    UncompressedSize,
    NameLength,
    ExtraLength,
    LocalOffset,
}

/// One structural edit of a document's bytes.
#[derive(Debug, Clone, Arbitrary)]
pub enum Mutation {
    FlipBytes { at: u32, mask: u8, count: u8 },
    Truncate { keep_permille: u16 },
    DuplicateChunk { start: u32, len: u16, times: u8 },
    ZipDirectory { field: ZipField, entry: u8, value: u32 },
    InsertRun { at: u32, byte: u8, length: RunLength },
    NestTags { at: u32, tag: u8, depth: Depth },
}

fn position(at: u32, len: usize) -> usize {
    if len == 0 { 0 } else { at as usize % len }
}

fn find_all(bytes: &[u8], needle: &[u8]) -> Vec<usize> {
    bytes
        .windows(needle.len())
        .enumerate()
        .filter_map(|(at, window)| (window == needle).then_some(at))
        .collect()
}

fn overwrite(bytes: &mut [u8], at: usize, value: &[u8]) {
    if let Some(target) = bytes.get_mut(at..at + value.len()) {
        target.copy_from_slice(value);
    }
}

impl Mutation {
    /// Apply the edit; an edit that does not fit the bytes (no zip directory, past the end) does nothing.
    pub fn apply(&self, bytes: &mut Vec<u8>) {
        match *self {
            Self::FlipBytes { at, mask, count } => {
                for step in 0..=usize::from(count % 16) {
                    let index = position(at, bytes.len()) + step;
                    if let Some(byte) = bytes.get_mut(index) {
                        *byte ^= mask.max(1);
                    }
                }
            }
            Self::Truncate { keep_permille } => {
                let keep = bytes.len() * usize::from(keep_permille % 1001) / 1000;
                bytes.truncate(keep);
            }
            Self::DuplicateChunk { start, len, times } => {
                let from = position(start, bytes.len());
                let to = (from + usize::from(len)).min(bytes.len());
                let chunk = bytes[from..to].to_vec();
                if chunk.is_empty() {
                    return;
                }
                let copies = usize::from(times % 64) + 1;
                let room = MAX_INPUT_BYTES.saturating_sub(bytes.len()) / chunk.len();
                let tail = bytes.split_off(to);
                for _ in 0..copies.min(room) {
                    bytes.extend_from_slice(&chunk);
                }
                bytes.extend_from_slice(&tail);
            }
            Self::ZipDirectory { field, entry, value } => zip_edit(bytes, field, entry, value),
            Self::InsertRun { at, byte, length } => {
                let count = length.bytes().min(MAX_INPUT_BYTES.saturating_sub(bytes.len()));
                let index = position(at, bytes.len());
                bytes.splice(index..index, std::iter::repeat_n(byte, count));
            }
            Self::NestTags { at, tag, depth } => {
                let name = ["div", "span", "ul", "blockquote", "table", "font"][usize::from(tag) % 6];
                let levels = depth
                    .levels()
                    .min(MAX_INPUT_BYTES.saturating_sub(bytes.len()) / (name.len() * 2 + 5));
                let mut nest = String::new();
                for _ in 0..levels {
                    nest.push_str(&format!("<{name}>"));
                }
                nest.push_str("deep");
                for _ in 0..levels {
                    nest.push_str(&format!("</{name}>"));
                }
                let index = position(at, bytes.len());
                bytes.splice(index..index, nest.into_bytes());
            }
        }
    }
}

fn zip_edit(bytes: &mut [u8], field: ZipField, entry: u8, value: u32) {
    let ends = find_all(bytes, b"PK\x05\x06");
    let Some(&eocd) = ends.last() else { return };
    let headers = find_all(bytes, b"PK\x01\x02");
    let header = (!headers.is_empty()).then(|| headers[usize::from(entry) % headers.len()]);
    let wide = value.to_le_bytes();
    let narrow = &wide[..2];
    match (field, header) {
        (ZipField::EntryCount, _) => {
            overwrite(bytes, eocd + 8, narrow);
            overwrite(bytes, eocd + 10, narrow);
        }
        (ZipField::DirectorySize, _) => overwrite(bytes, eocd + 12, &wide),
        (ZipField::DirectoryOffset, _) => overwrite(bytes, eocd + 16, &wide),
        (ZipField::Method, Some(at)) => overwrite(bytes, at + 10, narrow),
        (ZipField::Crc, Some(at)) => overwrite(bytes, at + 16, &wide),
        (ZipField::CompressedSize, Some(at)) => overwrite(bytes, at + 20, &wide),
        (ZipField::UncompressedSize, Some(at)) => overwrite(bytes, at + 24, &wide),
        (ZipField::NameLength, Some(at)) => overwrite(bytes, at + 28, narrow),
        (ZipField::ExtraLength, Some(at)) => overwrite(bytes, at + 30, narrow),
        (ZipField::LocalOffset, Some(at)) => overwrite(bytes, at + 42, &wide),
        (_, None) => {}
    }
}

/// A document of one format, mutated, and the name and type it is presented under.
#[derive(Debug)]
pub struct DocInput {
    /// The format the bytes were built from.
    pub format: Format,
    /// The format whose extension and MIME type the file carries; differs from `format` for a
    /// mislabelled file.
    pub labelled_as: Format,
    /// The document bytes.
    pub bytes: Vec<u8>,
}

impl DocInput {
    /// The file name the scan sees.
    pub fn file_name(&self) -> String {
        format!("input.{}", self.labelled_as.extension())
    }
}

/// Bytes of the header [`DocInput::decode`] reads: format, label and flags.
pub const ENVELOPE_HEADER: usize = 3;

/// The label byte meaning "named for the format the bytes were built from".
pub const LABEL_SAME: u8 = 0xFF;

/// The flag bit that makes the rest of the input the document itself, with no mutation.
pub const FLAG_VERBATIM: u8 = 1;

impl DocInput {
    /// Decode a fuzz input: `[format][label][flags]` then a payload. With [`FLAG_VERBATIM`] the payload is
    /// the document (a real file as a seed, or one libFuzzer mutates byte by byte); without it the payload
    /// drives structural mutations of the format's built-in valid document. `None` for an input too short
    /// to hold the header.
    pub fn decode(data: &[u8]) -> Option<Self> {
        let [format, label, flags, payload @ ..] = data else {
            return None;
        };
        let format = Format::ALL[usize::from(*format) % Format::ALL.len()];
        let labelled_as = if *label == LABEL_SAME {
            format
        } else {
            Format::ALL[usize::from(*label) % Format::ALL.len()]
        };
        let mut bytes = if flags & FLAG_VERBATIM == FLAG_VERBATIM {
            payload.to_vec()
        } else {
            let mut bytes = format.seed();
            let mut u = Unstructured::new(payload);
            let count = u.int_in_range::<u8>(0..=6).unwrap_or(0);
            for _ in 0..count {
                match Mutation::arbitrary(&mut u) {
                    Ok(mutation) => mutation.apply(&mut bytes),
                    Err(_) => break,
                }
            }
            bytes
        };
        bytes.truncate(MAX_INPUT_BYTES);
        Some(Self {
            format,
            labelled_as,
            bytes,
        })
    }
}

/// How long the single line of a [`TextInput`] is.
#[derive(Debug, Clone, Copy, Arbitrary)]
pub enum LineLength {
    Kib,
    SixtyFourKib,
    Mib,
    FourMib,
}

impl LineLength {
    fn bytes(self) -> usize {
        match self {
            Self::Kib => 1024,
            Self::SixtyFourKib => 64 * 1024,
            Self::Mib => 1024 * 1024,
            Self::FourMib => 4 * 1024 * 1024,
        }
    }
}

/// The longest single line a target builds. The 50 MB lines the document-lane issues were found with
/// need the black-box sweeps against a release binary: under the sanitizer an 8 MiB line already takes
/// 19 s and 1.3 GB (5 s and 0.3 GB for the same file in a release scan), so the fuzz targets stop here.
pub const HUGE_LINE_BYTES: usize = 4 * 1024 * 1024;

/// What a [`TextInput`] holds.
#[derive(Debug, Clone, Arbitrary)]
pub enum TextBody {
    /// Arbitrary text.
    Raw(String),
    /// One line of one repeated character, optionally as long as a target builds.
    LongLine { length: LineLength, byte: u8, huge: bool },
    /// An email with one header line and no body.
    HeaderOnlyEml { length: LineLength, huge: bool },
    /// HTML nested to a depth, with text inside.
    NestedHtml { depth: Depth, tag: u8 },
    /// A short unit repeated.
    Repeated { unit: String, times: u16 },
}

/// The format a [`TextInput`] is presented as.
#[derive(Debug, Clone, Copy, Arbitrary)]
pub enum TextKind {
    Plain,
    Markdown,
    Csv,
    Html,
    Eml,
}

impl TextKind {
    /// The format that names the file and its type.
    pub fn format(self) -> Format {
        match self {
            Self::Plain => Format::Plain,
            Self::Markdown => Format::Md,
            Self::Csv => Format::Csv,
            Self::Html => Format::Html,
            Self::Eml => Format::Eml,
        }
    }
}

/// Extracted-text-shaped input for the chunking target.
#[derive(Debug)]
pub struct TextInput {
    pub kind: TextKind,
    pub text: String,
    pub max_chars: usize,
    pub overlap: usize,
}

fn ascii_char(byte: u8) -> char {
    char::from(b'a' + byte % 26)
}

impl TextBody {
    fn into_text(self) -> String {
        match self {
            Self::Raw(text) => text,
            Self::LongLine { length, byte, huge } => {
                let len = if huge { HUGE_LINE_BYTES } else { length.bytes() };
                std::iter::repeat_n(ascii_char(byte), len).collect()
            }
            Self::HeaderOnlyEml { length, huge } => {
                let len = if huge { HUGE_LINE_BYTES } else { length.bytes() };
                format!("From: a@example.com\r\nSubject: {}\r\n\r\n", "s".repeat(len))
            }
            Self::NestedHtml { depth, tag } => {
                let name = ["div", "span", "ul", "blockquote"][usize::from(tag) % 4];
                let levels = depth.levels();
                format!(
                    "<html><body>{}deep text{}<p>after</p></body></html>",
                    format!("<{name}>").repeat(levels),
                    format!("</{name}>").repeat(levels)
                )
            }
            Self::Repeated { unit, times } => {
                let times = usize::from(times).min(MAX_INPUT_BYTES / unit.len().max(1));
                unit.repeat(times)
            }
        }
    }
}

impl<'a> Arbitrary<'a> for TextInput {
    fn arbitrary(u: &mut Unstructured<'a>) -> Result<Self> {
        let kind = TextKind::arbitrary(u)?;
        // The longest lines are slow, so they are rare: one input in 32 may ask for one.
        let allow_huge = u.ratio(1, 32)?;
        let body = match TextBody::arbitrary(u)? {
            TextBody::LongLine { length, byte, huge } => TextBody::LongLine {
                length,
                byte,
                huge: huge && allow_huge,
            },
            TextBody::HeaderOnlyEml { length, huge } => TextBody::HeaderOnlyEml {
                length,
                huge: huge && allow_huge,
            },
            other => other,
        };
        // The window and overlap a configuration may hold; a one-character window is not one.
        let max_chars = u.int_in_range::<usize>(100..=4096)?;
        let overlap = u.int_in_range::<usize>(0..=max_chars - 1)?;
        Ok(Self {
            kind,
            text: body.into_text(),
            max_chars,
            overlap,
        })
    }
}

/// A scratch directory of this process for a target, created on first use.
pub fn work_dir(target: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir()
        .join("basemind-fuzz")
        .join("docs")
        .join("work")
        .join(format!("{target}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create the scratch directory");
    dir
}
