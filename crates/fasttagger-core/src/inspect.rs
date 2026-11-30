//! The structure of a photo, whichever of the formats it is that FastTagger edits: what the planner and
//! the transaction ask of it. The answers are those of the inspector of the format, [`crate::jpeg`],
//! [`crate::png`] or [`crate::heic`].

use crate::heic::{self, HeicStructure};
use crate::jpeg::{self, Container, IptcText, JpegStructure, Moves, Risk, SegmentClass};
use crate::model::{Refusal, RefusalCode};
use crate::plan::{Effect, Footprint};
use crate::png::{self, ChunkClass, PngStructure};
use serde::Serialize;

/// The structure of one photo. What does not start as another format does is looked at as a JPEG, and
/// that inspector says what is wrong with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Structure {
    Jpeg(JpegStructure),
    Png(PngStructure),
    Heic(HeicStructure),
}

/// Whether readers of this photo's format go by the digest of the IPTC block. The start of the photo says it.
pub fn has_digest(start: &[u8]) -> bool {
    !png::is_png(start) && !heic::is_heic(start)
}

/// The same as [`Structure::takes_iptc`], said by the start of the photo.
pub fn takes_iptc(start: &[u8]) -> bool {
    !heic::is_heic(start)
}

/// The same as [`Structure::is_turned_by_properties`], said by the start of the photo.
pub fn is_turned_by_properties(start: &[u8]) -> bool {
    heic::is_heic(start)
}

impl Structure {
    pub fn of(bytes: &[u8]) -> Structure {
        if png::is_png(bytes) {
            Structure::Png(png::inspect(bytes))
        } else if heic::is_heic(bytes) {
            Structure::Heic(heic::inspect(bytes))
        } else {
            Structure::Jpeg(jpeg::inspect(bytes))
        }
    }

    pub fn jpeg(&self) -> Option<&JpegStructure> {
        match self {
            Structure::Jpeg(jpeg) => Some(jpeg),
            Structure::Png(_) | Structure::Heic(_) => None,
        }
    }

    pub fn has_iptc(&self) -> bool {
        match self {
            Structure::Jpeg(jpeg) => jpeg.has_iptc(),
            Structure::Png(png) => png.has_iptc(),
            Structure::Heic(_) => false,
        }
    }

    /// How many IPTC blocks the photo has that an edit writes, each with its own tags (SPEC.md §10.5, §10.7):
    /// those of a JPEG, and one of a PNG, whose profiles hold the same block where both have one.
    pub fn iptc_blocks(&self) -> usize {
        match self {
            Structure::Jpeg(jpeg) => jpeg.iptc_texts().len(),
            Structure::Png(png) => usize::from(png.has_iptc()),
            Structure::Heic(_) => 0,
        }
    }

    /// Whether the format has a place for an IPTC block. A HEIC has none: neither ExifTool nor FPT writes one
    /// there (measured), so keywords are the XMP tag alone (SPEC.md §6.5).
    pub fn takes_iptc(&self) -> bool {
        !matches!(self, Structure::Heic(_))
    }

    /// Whether the picture is shown turned by the properties of its item (`irot`, `imir`) and not by its EXIF
    /// orientation, which readers do not look at there (a HEIC). Its orientation is that of
    /// the properties, and a turn changes them.
    pub fn is_turned_by_properties(&self) -> bool {
        matches!(self, Structure::Heic(_))
    }

    /// The same as [`has_digest`].
    pub fn has_digest(&self) -> bool {
        match self {
            Structure::Jpeg(_) => true,
            Structure::Png(_) | Structure::Heic(_) => false,
        }
    }

    pub fn iptc_text(&self) -> Option<IptcText> {
        match self {
            Structure::Jpeg(jpeg) => jpeg.iptc_text(),
            Structure::Png(png) => png.iptc_text(),
            Structure::Heic(_) => None,
        }
    }

    pub fn keeps_iptc_text_beyond_ascii(&self, effects: &[Effect]) -> bool {
        match self {
            Structure::Jpeg(jpeg) => jpeg.keeps_iptc_text_beyond_ascii(effects),
            Structure::Png(png) => png.keeps_iptc_text_beyond_ascii(effects),
            Structure::Heic(_) => false,
        }
    }

    pub fn has_xmp(&self) -> bool {
        match self {
            Structure::Jpeg(jpeg) => jpeg.has(SegmentClass::Xmp),
            Structure::Png(png) => png.has(ChunkClass::Xmp),
            Structure::Heic(heic) => heic.has_xmp(),
        }
    }

    /// Whether the photo has an EXIF block.
    pub fn has_exif(&self) -> bool {
        match self {
            Structure::Jpeg(jpeg) => jpeg.has(SegmentClass::Exif),
            Structure::Png(png) => png.has(ChunkClass::Exif),
            Structure::Heic(heic) => heic.exif_at.is_some(),
        }
    }

    /// Whether an XMP packet goes when an edit leaves nothing in it. That of a HEIC stays, without a tag.
    pub fn removes_empty_xmp(&self) -> bool {
        !matches!(self, Structure::Heic(_))
    }

    /// Whether the XMP packet is in another chunk than the one that the specification gives it, or is
    /// compressed there: an edit puts it where it belongs.
    pub fn has_old_form_of_xmp(&self) -> bool {
        match self {
            Structure::Jpeg(_) | Structure::Heic(_) => false,
            Structure::Png(png) => png.has_old_form_of_xmp,
        }
    }

    pub fn has_extended_xmp(&self) -> bool {
        self.jpeg().is_some_and(|jpeg| jpeg.has(SegmentClass::ExtendedXmp))
    }

    /// See [`JpegStructure::has_split_photoshop`]. Only a JPEG splits such a list.
    pub fn has_split_photoshop(&self, block: bool, digests: bool) -> bool {
        self.jpeg().is_some_and(|jpeg| jpeg.has_split_photoshop(block, digests))
    }

    /// See [`JpegStructure::is_photoshop_too_long_with`]. Only a JPEG has that limit.
    pub fn is_photoshop_too_long_with(&self, more: u64, block: bool, digests: bool) -> bool {
        self.jpeg()
            .is_some_and(|jpeg| jpeg.is_photoshop_too_long_with(more, block, digests))
    }

    pub fn risks_for(&self, containers: &[Container]) -> Vec<Risk> {
        match self {
            Structure::Jpeg(jpeg) => jpeg.risks_for(containers),
            Structure::Png(png) => png.risks_for(containers),
            Structure::Heic(heic) => heic.risks_for(containers),
        }
    }

    /// Why no edit of this photo can be verified, whatever the edit is.
    pub fn refusal(&self) -> Option<Refusal> {
        match self {
            Structure::Jpeg(jpeg) => jpeg.refusal(),
            Structure::Png(png) => png.refusal(),
            Structure::Heic(heic) => heic.refusal(),
        }
    }

    /// Why a write that changes `containers` cannot be verified for this photo.
    pub fn refusal_for(&self, containers: &[Container]) -> Option<Refusal> {
        match self {
            Structure::Jpeg(jpeg) => jpeg.refusal_for(containers),
            Structure::Png(png) => png.refusal_for(containers),
            Structure::Heic(heic) => heic.refusal_for(containers),
        }
    }

    /// Why a photo with this name is not edited: the name is that of another format. Other programs go
    /// by it (ExifTool refuses to write such a file, observed), so nobody knows what they see.
    pub fn refusal_of_name(&self, name: &str) -> Option<Refusal> {
        const FORMATS: [(&str, &[&str]); 3] = [
            ("JPEG", &JPEG_EXTENSIONS),
            ("PNG", &PNG_EXTENSIONS),
            ("HEIC", &HEIC_EXTENSIONS),
        ];
        let found = match self {
            Structure::Jpeg(_) => "JPEG",
            Structure::Png(_) => "PNG",
            Structure::Heic(_) => "HEIC",
        };
        let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
        let says = |extensions: &[&str]| extensions.iter().any(|known| extension.eq_ignore_ascii_case(known));
        let (named, _) = FORMATS.iter().find(|(_, extensions)| says(extensions))?;
        (*named != found).then(|| {
            Refusal::new(
                RefusalCode::UnsupportedProfile,
                format!(
                    "This photo is read-only: its name says that it is a {named} file, and it is a {found} file. Give it the right name first."
                ),
            )
        })
    }
}

/// The extensions of the formats' file names, in lower case. FPT lists a HEIC with the first of its three only
/// (observed); ExifTool takes each of them for one.
pub const JPEG_EXTENSIONS: [&str; 3] = ["jpg", "jpeg", "jpe"];
pub const PNG_EXTENSIONS: [&str; 1] = ["png"];
pub const HEIC_EXTENSIONS: [&str; 3] = ["heic", "heif", "hif"];

const OTHER_FORMAT: &str = "the prepared file is not of the format of the photo";

/// Compares a prepared file with its source: [`jpeg::compare`], [`png::compare`], [`heic::compare`].
pub fn compare(source: &Structure, prepared: &Structure, changed: &[Container]) -> Vec<String> {
    match (source, prepared) {
        (Structure::Jpeg(source), Structure::Jpeg(prepared)) => jpeg::compare(source, prepared, changed),
        (Structure::Png(source), Structure::Png(prepared)) => png::compare(source, prepared, changed),
        (Structure::Heic(source), Structure::Heic(prepared)) => heic::compare(source, prepared, changed),
        _ => vec![OTHER_FORMAT.to_string()],
    }
}

/// Compares the inside of the edited containers: [`jpeg::compare_inside`], [`png::compare_inside`],
/// [`heic::compare_inside`].
pub fn compare_inside(
    source: (&Structure, &[u8]),
    prepared: (&Structure, &[u8]),
    footprint: &Footprint,
) -> Vec<String> {
    match (source.0, prepared.0) {
        (Structure::Jpeg(before), Structure::Jpeg(after)) => {
            jpeg::compare_inside((before, source.1), (after, prepared.1), footprint)
        }
        (Structure::Png(before), Structure::Png(after)) => {
            png::compare_inside((before, source.1), (after, prepared.1), footprint)
        }
        (Structure::Heic(before), Structure::Heic(after)) => {
            heic::compare_inside((before, source.1), (after, prepared.1), footprint)
        }
        _ => vec![OTHER_FORMAT.to_string()],
    }
}

/// How far the parts of a photo moved that tags give a position of. Readers of a PNG show none: what
/// its EXIF block holds the place of counts from the block itself (observed with the oracle). In a HEIC
/// they count from the start of the file, as in a JPEG.
pub fn moves(source: &Structure, prepared: &Structure) -> Moves {
    match (source, prepared) {
        (Structure::Jpeg(source), Structure::Jpeg(prepared)) => jpeg::moves(source, prepared),
        (Structure::Heic(source), Structure::Heic(prepared)) => Moves {
            exif: heic::moved_exif(source, prepared),
            ..Moves::default()
        },
        _ => Moves::default(),
    }
}
