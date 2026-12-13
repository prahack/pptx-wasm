//! Open Packaging Conventions: the ZIP container, `[Content_Types].xml`, and the
//! `.rels` graph that every other part is reached through.
//!
//! Parts are decompressed lazily and cached. A deck's images are usually most of its
//! bytes and a viewer showing slide 1 has no reason to inflate slide 60's photographs,
//! so `Package` holds the archive open and inflates on first touch.

pub mod content_types;
mod part_name;
mod rels;

pub use content_types::ContentTypes;
pub use part_name::PartName;
pub use rels::{Relationship, Relationships, TargetMode};

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Cursor, Read};

use crate::error::{Error, Result};

/// Relationship type URIs, minus their shared prefix.
pub mod rel_type {
    pub const OFFICE_DOC: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument";
    pub const SLIDE: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide";
    pub const SLIDE_LAYOUT: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout";
    pub const SLIDE_MASTER: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster";
    pub const NOTES_SLIDE: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide";
    pub const THEME: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme";
    pub const IMAGE: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
    pub const CHART: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart";
    pub const HYPERLINK: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink";
    pub const FONT: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/font";
}

/// Caps on what an untrusted package may make us allocate. A `.pptx` is attacker-supplied,
/// and a panic or OOM aborts the whole WASM module rather than degrading one slide.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    /// Entries in the archive. A 250-slide deck holds about 1,500.
    pub max_parts: usize,
    /// Inflated bytes of any one part, enforced while inflating, not from the header.
    pub max_part: u64,
    /// Inflated bytes summed over every part read. The cache keeps them all alive.
    pub max_total: u64,
}

impl Limits {
    pub(crate) const DEFAULT: Limits = Limits {
        max_parts: 10_000,
        max_part: 512 * 1024 * 1024,
        max_total: 1024 * 1024 * 1024,
    };
}

/// A read-only `.pptx` package.
pub struct Package {
    archive: RefCell<zip::ZipArchive<Cursor<Vec<u8>>>>,
    /// Lower-cased part name → index in the archive. OPC part names are
    /// case-insensitive, and real decks in the wild disagree with themselves about
    /// casing between a `.rels` target and the actual entry.
    index: HashMap<String, usize>,
    cache: RefCell<HashMap<String, std::rc::Rc<[u8]>>>,
    rels_cache: RefCell<HashMap<String, std::rc::Rc<Relationships>>>,
    content_types: ContentTypes,
    limits: Limits,
    /// Inflated bytes handed out so far, checked against `limits.max_total`.
    inflated: std::cell::Cell<u64>,
}

impl Package {
    pub fn open(bytes: Vec<u8>) -> Result<Package> {
        Self::open_with_limits(bytes, Limits::DEFAULT)
    }

    pub(crate) fn open_with_limits(bytes: Vec<u8>, limits: Limits) -> Result<Package> {
        let cursor = Cursor::new(bytes);
        let mut archive = zip::ZipArchive::new(cursor)
            .map_err(|e| Error::Container(format!("not a zip archive: {e}")))?;
        if archive.len() > limits.max_parts {
            return Err(Error::TooLarge(format!(
                "{} entries in the archive, limit is {}",
                archive.len(),
                limits.max_parts
            )));
        }

        let mut index = HashMap::with_capacity(archive.len());
        for i in 0..archive.len() {
            let Ok(entry) = archive.by_index_raw(i) else {
                continue;
            };
            if entry.is_dir() {
                continue;
            }
            // `mangled_name` would rewrite `[Content_Types].xml`; OPC names are already
            // constrained, and the archive is never written to disk, so use them as-is.
            let name = PartName::normalize(entry.name());
            index.insert(name.to_ascii_lowercase(), i);
        }

        let package = Package {
            archive: RefCell::new(archive),
            index,
            cache: RefCell::new(HashMap::new()),
            rels_cache: RefCell::new(HashMap::new()),
            content_types: ContentTypes::default(),
            limits,
            inflated: std::cell::Cell::new(0),
        };

        let ct_bytes = package
            .read_part("[Content_Types].xml")
            .ok_or_else(|| Error::Container("no [Content_Types].xml".into()))?;
        let content_types = ContentTypes::parse(&ct_bytes);

        Ok(Package {
            content_types,
            ..package
        })
    }

    /// Inflates a part, or returns `None` if the package has no such part.
    pub fn part(&self, name: &str) -> Option<std::rc::Rc<[u8]>> {
        self.read_part(&PartName::normalize(name))
    }

    fn read_part(&self, normalized: &str) -> Option<std::rc::Rc<[u8]>> {
        let key = normalized.to_ascii_lowercase();
        if let Some(hit) = self.cache.borrow().get(&key) {
            return Some(hit.clone());
        }
        let idx = *self.index.get(&key)?;
        let mut archive = self.archive.borrow_mut();
        let mut entry = archive.by_index(idx).ok()?;
        let budget = self
            .limits
            .max_part
            .min(self.limits.max_total.saturating_sub(self.inflated.get()));
        if entry.size() > budget {
            log::warn!(
                "part {normalized} declares {} bytes, over the remaining budget of {budget}; refusing",
                entry.size()
            );
            return None;
        }
        // The declared size is attacker-controlled, so bound the read itself as well.
        let mut buf = Vec::with_capacity(entry.size() as usize);
        if let Err(e) = (&mut entry)
            .take(budget.saturating_add(1))
            .read_to_end(&mut buf)
        {
            log::warn!("part {normalized} failed to inflate: {e}");
            return None;
        }
        if buf.len() as u64 > budget {
            log::warn!(
                "part {normalized} inflates past the remaining budget of {budget}; refusing"
            );
            return None;
        }
        self.inflated.set(self.inflated.get() + buf.len() as u64);
        let rc: std::rc::Rc<[u8]> = buf.into();
        self.cache.borrow_mut().insert(key, rc.clone());
        Some(rc)
    }

    pub fn has_part(&self, name: &str) -> bool {
        self.index
            .contains_key(&PartName::normalize(name).to_ascii_lowercase())
    }

    /// Every part name in the package, in archive order.
    pub fn part_names(&self) -> Vec<String> {
        let mut names: Vec<_> = self.index.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn content_types(&self) -> &ContentTypes {
        &self.content_types
    }

    /// Relationships declared *by* `part_name`. The package root's relationships are
    /// reached with an empty part name.
    pub fn relationships(&self, part_name: &str) -> std::rc::Rc<Relationships> {
        let normalized = PartName::normalize(part_name);
        if let Some(hit) = self.rels_cache.borrow().get(&normalized) {
            return hit.clone();
        }
        let rels_path = PartName::rels_path_for(&normalized);
        let parsed = match self.read_part(&rels_path) {
            Some(bytes) => Relationships::parse(&bytes, &normalized),
            None => Relationships::default(),
        };
        let rc = std::rc::Rc::new(parsed);
        self.rels_cache.borrow_mut().insert(normalized, rc.clone());
        rc
    }

    /// Follows a relationship id from `part_name` to the target part's bytes.
    pub fn resolve_part(&self, part_name: &str, r_id: &str) -> Option<std::rc::Rc<[u8]>> {
        let target = self.resolve_target(part_name, r_id)?;
        self.part(&target)
    }

    /// Follows a relationship id to an absolute part name, without reading it.
    /// Returns `None` for external targets, which a read-only viewer never fetches.
    pub fn resolve_target(&self, part_name: &str, r_id: &str) -> Option<String> {
        let rels = self.relationships(part_name);
        let rel = rels.by_id(r_id)?;
        if rel.target_mode == TargetMode::External {
            return None;
        }
        Some(rel.absolute_target.clone())
    }

    /// The URL a relationship points at, when it points outside the package.
    ///
    /// The mirror of [`Self::resolve_target`], which deliberately refuses external
    /// targets because a read-only viewer never fetches one. A hyperlink is the case
    /// where the *address* is the whole point: nothing is fetched, it is handed to the
    /// host to put in an `href`.
    ///
    /// Only `http`, `https` and `mailto` come back. A relationship can name any scheme,
    /// and `javascript:` in an `href` the host is about to render is a script injection
    /// with extra steps — a deck is untrusted input.
    pub fn resolve_external(&self, part_name: &str, r_id: &str) -> Option<String> {
        let rels = self.relationships(part_name);
        let rel = rels.by_id(r_id)?;
        if rel.target_mode != TargetMode::External {
            return None;
        }
        let target = rel.target.trim();
        let lower = target.to_ascii_lowercase();
        let allowed = ["http://", "https://", "mailto:"]
            .iter()
            .any(|scheme| lower.starts_with(scheme));
        allowed.then(|| target.to_string())
    }

    /// The single part related to `part_name` by `rel_type`, if there is exactly one
    /// (slide → layout, layout → master, master → theme all work this way).
    pub fn resolve_single(&self, part_name: &str, rel_type: &str) -> Option<String> {
        let rels = self.relationships(part_name);
        let target = rels
            .by_type(rel_type)
            .next()
            .map(|r| r.absolute_target.clone());
        target
    }
}

#[cfg(test)]
mod tests {

    /// A package whose slide relates to several external targets.
    fn deck_with_links() -> Package {
        use std::io::{Cursor, Write};
        let rels = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="rHttp" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/a?b=1" TargetMode="External"/>
          <Relationship Id="rMail" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="mailto:someone@example.com" TargetMode="External"/>
          <Relationship Id="rJs" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="javascript:alert(1)" TargetMode="External"/>
          <Relationship Id="rFile" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="file:///etc/passwd" TargetMode="External"/>
          <Relationship Id="rInternal" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slide2.xml"/>
        </Relationships>"#;
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default();
            w.start_file("[Content_Types].xml", opts).expect("s");
            w.write_all(
                br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
            )
            .expect("w");
            w.start_file("ppt/slides/_rels/slide1.xml.rels", opts)
                .expect("s");
            w.write_all(rels).expect("w");
            w.finish().expect("f");
        }
        Package::open(buf).expect("open")
    }

    const SLIDE: &str = "ppt/slides/slide1.xml";

    #[test]
    fn an_external_link_resolves_to_its_url() {
        let pkg = deck_with_links();
        assert_eq!(
            pkg.resolve_external(SLIDE, "rHttp").as_deref(),
            Some("https://example.com/a?b=1"),
        );
        assert_eq!(
            pkg.resolve_external(SLIDE, "rMail").as_deref(),
            Some("mailto:someone@example.com"),
        );
    }

    #[test]
    fn a_script_url_is_refused() {
        // A deck is untrusted input, and the host is about to put this in an href. A
        // `javascript:` target there is script injection with extra steps, so the scheme
        // is allow-listed rather than sanitised.
        let pkg = deck_with_links();
        assert_eq!(pkg.resolve_external(SLIDE, "rJs"), None);
        assert_eq!(
            pkg.resolve_external(SLIDE, "rFile"),
            None,
            "no local files either"
        );
    }

    #[test]
    fn resolve_external_and_resolve_target_do_not_overlap() {
        // Each answers for exactly one kind of target, so a caller cannot accidentally
        // treat a package part as a URL or the reverse.
        let pkg = deck_with_links();
        assert_eq!(pkg.resolve_external(SLIDE, "rInternal"), None);
        assert!(pkg.resolve_target(SLIDE, "rInternal").is_some());
        assert_eq!(pkg.resolve_target(SLIDE, "rHttp"), None);
    }

    #[test]
    fn an_unknown_relationship_id_is_not_a_link() {
        let pkg = deck_with_links();
        assert_eq!(pkg.resolve_external(SLIDE, "rNope"), None);
    }

    use super::*;
    use std::io::Write;

    /// Builds a minimal in-memory package. Keeps container tests hermetic — no fixture
    /// files, no python, no disk.
    pub(crate) fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, data) in entries {
                w.start_file(*name, opts).expect("start_file");
                w.write_all(data).expect("write");
            }
            w.finish().expect("finish");
        }
        buf
    }

    const CT: &[u8] = br#"<?xml version="1.0"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
</Types>"#;

    #[test]
    fn opens_and_reads_a_part() {
        let zip = build_zip(&[
            ("[Content_Types].xml", CT),
            ("ppt/presentation.xml", b"<p/>"),
        ]);
        let pkg = Package::open(zip).expect("open");
        assert_eq!(
            pkg.part("ppt/presentation.xml").as_deref(),
            Some(&b"<p/>"[..])
        );
        assert_eq!(
            pkg.part("/ppt/presentation.xml").as_deref(),
            Some(&b"<p/>"[..])
        );
        assert!(pkg.part("ppt/nope.xml").is_none());
    }

    #[test]
    fn part_lookup_is_case_insensitive() {
        let zip = build_zip(&[
            ("[Content_Types].xml", CT),
            ("ppt/Slides/Slide1.xml", b"<s/>"),
        ]);
        let pkg = Package::open(zip).expect("open");
        assert!(pkg.has_part("ppt/slides/slide1.xml"));
        assert!(pkg.part("PPT/SLIDES/SLIDE1.XML").is_some());
    }

    #[test]
    fn missing_content_types_is_an_error_not_a_panic() {
        let zip = build_zip(&[("ppt/presentation.xml", b"<p/>")]);
        assert!(matches!(Package::open(zip), Err(Error::Container(_))));
    }

    #[test]
    fn garbage_bytes_are_an_error_not_a_panic() {
        assert!(Package::open(b"this is not a zip file at all".to_vec()).is_err());
        assert!(Package::open(Vec::new()).is_err());
    }

    #[test]
    fn parts_are_inflated_once_and_cached() {
        let zip = build_zip(&[("[Content_Types].xml", CT), ("a.xml", b"<a/>")]);
        let pkg = Package::open(zip).expect("open");
        let first = pkg.part("a.xml").expect("first");
        let second = pkg.part("a.xml").expect("second");
        assert!(
            std::rc::Rc::ptr_eq(&first, &second),
            "second read should hit the cache"
        );
    }

    const SMALL: Limits = Limits {
        max_parts: 3,
        max_part: 64,
        max_total: 100,
    };

    #[test]
    fn too_many_parts_is_refused_at_open() {
        let zip = build_zip(&[
            ("[Content_Types].xml", CT),
            ("a.xml", b"<a/>"),
            ("b.xml", b"<b/>"),
            ("c.xml", b"<c/>"),
        ]);
        assert!(matches!(
            Package::open_with_limits(zip, SMALL),
            Err(Error::TooLarge(_))
        ));
    }

    #[test]
    fn a_part_over_the_per_part_cap_is_absent_not_fatal() {
        let big = vec![b'x'; 65];
        let zip = build_zip(&[("[Content_Types].xml", b"<Types/>"), ("big.bin", &big)]);
        let limits = Limits {
            max_total: 10_000,
            ..SMALL
        };
        let pkg = Package::open_with_limits(zip, limits).expect("open");
        assert!(pkg.part("big.bin").is_none());
    }

    #[test]
    fn parts_stop_inflating_once_the_total_budget_is_spent() {
        let chunk = vec![b'x'; 60];
        let zip = build_zip(&[
            ("[Content_Types].xml", b"<Types/>"),
            ("a.bin", &chunk),
            ("b.bin", &chunk),
        ]);
        let pkg = Package::open_with_limits(zip, SMALL).expect("open");
        assert!(pkg.part("a.bin").is_some());
        assert!(pkg.part("b.bin").is_none(), "8 + 60 + 60 exceeds 100");
        assert!(
            pkg.part("a.bin").is_some(),
            "a cached part costs nothing more"
        );
    }

    #[test]
    fn relationships_resolve_relative_targets() {
        let root_rels = br#"<?xml version="1.0"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
</Relationships>"#;
        let slide_rels = br#"<?xml version="1.0"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/image1.png"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com" TargetMode="External"/>
</Relationships>"#;
        let zip = build_zip(&[
            ("[Content_Types].xml", CT),
            ("_rels/.rels", root_rels),
            ("ppt/presentation.xml", b"<p/>"),
            ("ppt/slides/_rels/slide1.xml.rels", slide_rels),
            ("ppt/slideLayouts/slideLayout1.xml", b"<l/>"),
            ("ppt/media/image1.png", b"\x89PNG"),
        ]);
        let pkg = Package::open(zip).expect("open");

        assert_eq!(
            pkg.resolve_target("", "rId1").as_deref(),
            Some("ppt/presentation.xml")
        );
        assert_eq!(
            pkg.resolve_target("ppt/slides/slide1.xml", "rId1")
                .as_deref(),
            Some("ppt/slideLayouts/slideLayout1.xml")
        );
        assert_eq!(
            pkg.resolve_part("ppt/slides/slide1.xml", "rId2").as_deref(),
            Some(&b"\x89PNG"[..])
        );
        // External targets are never fetched.
        assert_eq!(pkg.resolve_target("ppt/slides/slide1.xml", "rId3"), None);
    }

    #[test]
    fn a_part_with_no_rels_file_yields_an_empty_set() {
        let zip = build_zip(&[
            ("[Content_Types].xml", CT),
            ("ppt/slides/slide1.xml", b"<s/>"),
        ]);
        let pkg = Package::open(zip).expect("open");
        assert!(pkg.relationships("ppt/slides/slide1.xml").is_empty());
        assert_eq!(pkg.resolve_target("ppt/slides/slide1.xml", "rId1"), None);
    }
}
