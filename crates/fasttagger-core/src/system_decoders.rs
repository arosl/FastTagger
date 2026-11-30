//! The decoders of the operating system, for the one kind of picture that FastTagger has no decoder of its own
//! for: the HEVC picture of a HEIC (SPEC.md §2, §10.8). WIC on Windows, ImageIO
//! on macOS, and nothing elsewhere. FastTagger ships no HEVC decoder (patents, size).
//!
//! **The one module of the core with `unsafe` besides `fsops.rs`**, as an exception to the workspace rule
//! `unsafe_code = "deny"`: the decoders are COM objects and C functions, which no safe crate of the policy
//! reaches. Each call gets buffers that the function itself owns and returns plain Rust data.
//!
//! What comes here has passed FastTagger's own bounds already (SPEC.md §14.1: the size of the file, the pixels
//! that the container declares; [`crate::thumbs`]). The decoder of the system runs in FastTagger's process and
//! reads untrusted bytes, as Explorer and Finder do with the same files; the size that it reports is checked
//! again before it decodes a pixel.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// What the system lacks to show the picture of a HEIC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lacking {
    /// Windows without the HEIF extension (WIC: `88982F8B`).
    Heif,
    /// Windows with the HEIF extension and without the HEVC one (`C00D5212`).
    Hevc,
    /// A system for which FastTagger uses no decoder.
    Decoder,
}

impl Lacking {
    pub const ALL: [Lacking; 3] = [Lacking::Heif, Lacking::Hevc, Lacking::Decoder];

    /// Why the picture is not shown, and what the user can do about it.
    pub fn sentence(self) -> &'static str {
        match self {
            Lacking::Heif => {
                "this Windows has no decoder for HEIF pictures: install “HEIF Image Extensions” from the Microsoft Store"
            }
            Lacking::Hevc => {
                "this Windows has no decoder for HEVC: install “HEVC Video Extensions” from the Microsoft Store"
            }
            Lacking::Decoder => "this system has no decoder for the picture of a HEIC",
        }
    }

    /// The same in the one line that a cell of the grid has room for.
    pub fn line(self) -> &'static str {
        match self {
            Lacking::Heif => "no HEIF decoder",
            Lacking::Hevc => "no HEVC decoder",
            Lacking::Decoder => "no HEIC decoder",
        }
    }
}

/// Why the system's decoder gave no picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Every macOS since 10.13 has its decoder.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Lacking(Lacking),
    /// Where there is no decoder, nothing else goes wrong.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    Other(String),
}

/// What is asked of the decoder. Where there is none, nothing reads it.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) struct Request<'a> {
    /// The whole file.
    pub bytes: &'a [u8],
    /// The longer side of the picture that is wanted, at most; [`crate::thumbs::FULL`] for all of it.
    pub edge: u32,
    /// The file's thumbnail that is large enough, as a HEIC of its own ([`crate::heic::thumbnail_alone`]): it is
    /// tried first. WIC finds it in the file itself; ImageIO is given this.
    pub thumbnail: Option<&'a [u8]>,
    /// The size of the picture as it is shown, from the container: a thumbnail of another shape is not taken.
    pub shown: (u32, u32),
    /// The most pixels that the decoder may make.
    pub largest: u64,
}

/// A decoded picture, turned as it is shown: 8-bit RGB, row by row.
pub(crate) struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    /// It is the thumbnail that the file holds.
    pub thumbnail: bool,
    /// The colours are sRGB already. Otherwise they are those of the picture's colour profile.
    pub srgb: bool,
}

/// What the system was found to lack last, and when. A decoder that is missing is missing for every file, and WIC takes
/// some 220 ms to say so each time, also for a file of a few hundred bytes (Windows 11 without the HEIF extension,
/// measured in the VM): a grid asks several sizes of each photo. It is asked again after [`ASK_AGAIN`], so that an
/// extension installed meanwhile is used without a restart.
static LACKING: Mutex<Option<(Lacking, Instant)>> = Mutex::new(None);
const ASK_AGAIN: Duration = Duration::from_secs(30);
/// How often the decoder of the system was asked, for the tests.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// How often the decoder of the system has been asked in this process: an answer that it lacks is not
/// asked for again at once.
#[doc(hidden)]
pub fn times_asked() -> u64 {
    ASKED.load(Ordering::Relaxed)
}

/// What the system still lacks at `now`, after it lacked `remembered`.
fn still_lacking(remembered: Option<(Lacking, Instant)>, now: Instant) -> Option<Lacking> {
    let (lacking, since) = remembered?;
    (now.saturating_duration_since(since) < ASK_AGAIN).then_some(lacking)
}

/// Decodes the HEVC picture of a HEIC, with the embedded thumbnail first where it is asked for.
pub(crate) fn heic(request: &Request<'_>) -> Result<Decoded, Failure> {
    let remembered = || LACKING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(lacking) = still_lacking(*remembered(), Instant::now()) {
        return Err(Failure::Lacking(lacking));
    }
    ASKED.fetch_add(1, Ordering::Relaxed);
    let outcome = ask(request);
    if let Err(Failure::Lacking(lacking)) = &outcome {
        *remembered() = Some((*lacking, Instant::now()));
    }
    outcome
}

fn ask(request: &Request<'_>) -> Result<Decoded, Failure> {
    #[cfg(windows)]
    return wic::decode(request);
    #[cfg(target_os = "macos")]
    return image_io::decode(request);
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = request;
        Err(Failure::Lacking(Lacking::Decoder))
    }
}

/// A thumbnail of `size` has the shape of a picture of `shown`, within what rounding makes of it. One of another
/// shape belongs to an earlier version of the picture, or is turned in another way.
pub(crate) fn same_shape(size: (u32, u32), shown: (u32, u32)) -> bool {
    let (a, b) = (
        u64::from(size.0) * u64::from(shown.1),
        u64::from(size.1) * u64::from(shown.0),
    );
    a.abs_diff(b) <= u64::from(size.0.max(size.1)) * u64::from(shown.0.max(shown.1)) / 25
}

/// Pixels with alpha (RGBA, not premultiplied) shown on white, as the PNGs are.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn on_white(rgba: &[u8], rgb: &mut Vec<u8>) {
    for pixel in rgba.as_chunks::<4>().0 {
        let alpha = u32::from(pixel[3]);
        for value in &pixel[..3] {
            let on_white = u32::from(*value) * alpha + 255 * (255 - alpha);
            rgb.push(u8::try_from((on_white + 127) / 255).unwrap_or(255));
        }
    }
}

/// WIC (Windows Imaging Component) with the HEIF extension of the Microsoft Store, which needs its HEVC extension
/// for the picture (SPEC.md §11.2). It applies `irot` and `imir` itself.
#[cfg(windows)]
#[allow(unsafe_code)]
mod wic {
    use super::{Decoded, Failure, Lacking, Request, on_white, same_shape};
    use crate::thumbs::reduced;
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, WINCODEC_ERR_COMPONENTINITIALIZEFAILURE};
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICBitmapSource, IWICImagingFactory,
        WICBitmapCacheOnLoad, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
        WICDecodeMetadataCacheOnDemand, WICRect,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows::core::{HRESULT, Interface};

    /// `MF_E_TOPO_CODEC_NOT_FOUND`: Media Foundation has no decoder for the coding (HEVC).
    const NO_CODEC: HRESULT = HRESULT(0xC00D5212_u32 as i32);
    /// Rows that are converted at one time, so that a large picture is not held twice.
    const BAND: u32 = 256;

    pub fn decode(request: &Request<'_>) -> Result<Decoded, Failure> {
        // SAFETY: this thread may have a COM apartment already: then the call says so (`S_FALSE`, or
        // `RPC_E_CHANGED_MODE` for another kind, which WIC works in too), and it is left only as often as it was
        // entered. Every COM object is dropped inside `decoded`, before the apartment is left.
        let entered = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if entered.is_err() && entered != RPC_E_CHANGED_MODE {
            return Err(Failure::Other(format!(
                "Windows refused its decoders ({:08X})",
                entered.0
            )));
        }
        let mut doing = "reading it";
        let outcome = decoded(request, &mut doing);
        if entered.is_ok() {
            // SAFETY: pairs with the call above that entered the apartment.
            unsafe { CoUninitialize() };
        }
        // Only what says that the system lacks a decoder (measured in each state) counts as lacking: it is remembered
        // for every file. That no decoder takes these bytes (`88982F50`) is said of the file.
        outcome.map_err(|error| match error.code() {
            WINCODEC_ERR_COMPONENTINITIALIZEFAILURE => Failure::Lacking(Lacking::Heif),
            NO_CODEC => Failure::Lacking(Lacking::Hevc),
            code => Failure::Other(format!(
                "the decoder of Windows refused it ({:08X} while {doing})",
                code.0
            )),
        })?
    }

    /// `doing` says what the call that failed was for.
    fn decoded(request: &Request<'_>, doing: &mut &'static str) -> windows::core::Result<Result<Decoded, Failure>> {
        // SAFETY: the objects are made, used and dropped in this function, in the apartment of this thread. The
        // stream reads `request.bytes`, which live through the function; every buffer that a call writes to is a
        // slice of the size that the call is told.
        unsafe {
            let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = factory.CreateStream()?;
            stream.InitializeFromMemory(request.bytes)?;
            let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
            let frame = decoder.GetFrame(0)?;
            let size = |source: &IWICBitmapSource| -> windows::core::Result<(u32, u32)> {
                let (mut width, mut height) = (0, 0);
                source.GetSize(&mut width, &mut height)?;
                Ok((width, height))
            };
            let mut picked = None;
            if request.thumbnail.is_some() {
                *doing = "reading its thumbnail";
                // A file without one, or one that the decoder cannot read, leaves the picture. WIC gives a thumbnail of
                // 32 × 24 and then refuses to decode it (80070057, measured): it is decoded here, so that the picture
                // can still be taken.
                if let Ok(thumbnail) = frame.GetThumbnail()
                    && let Ok(thumbnail_size) = size(&thumbnail)
                {
                    let large_enough = thumbnail_size.0.max(thumbnail_size.1) >= request.edge;
                    if large_enough && same_shape(thumbnail_size, request.shown) {
                        let decoded = factory.CreateBitmapFromSource(&thumbnail, WICBitmapCacheOnLoad);
                        if let Ok(decoded) = decoded {
                            picked = Some((decoded.cast()?, thumbnail_size, true));
                        }
                    }
                }
            }
            *doing = "reading its size";
            let (source, (width, height), thumbnail) = match picked {
                Some(picked) => picked,
                None => {
                    let source: IWICBitmapSource = frame.cast()?;
                    let frame_size = size(&source)?;
                    (source, frame_size, false)
                }
            };
            // The decoder's own size of what it is about to decode, which the container did not have to tell.
            if width == 0 || height == 0 || u64::from(width) * u64::from(height) > request.largest {
                return Ok(Err(Failure::Other(format!("{width} × {height} pixels are too many"))));
            }
            *doing = "reducing it";
            let (columns, rows) = reduced((width, height), request.edge);
            let source = match (columns, rows) == (width, height) {
                true => source,
                false => {
                    let scaler = factory.CreateBitmapScaler()?;
                    scaler.Initialize(&source, columns, rows, WICBitmapInterpolationModeFant)?;
                    scaler.cast()?
                }
            };
            *doing = "decoding it";
            let converter = factory.CreateFormatConverter()?;
            converter.Initialize(
                &source,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let stride = columns * 4;
            let mut rgb = Vec::with_capacity(columns as usize * rows as usize * 3);
            let mut band = vec![0u8; stride as usize * BAND.min(rows) as usize];
            let mut row = 0;
            while row < rows {
                let count = BAND.min(rows - row);
                let rect = WICRect {
                    X: 0,
                    Y: row as i32,
                    Width: columns as i32,
                    Height: count as i32,
                };
                let part = &mut band[..stride as usize * count as usize];
                converter.CopyPixels(&rect, stride, part)?;
                on_white(part, &mut rgb);
                row += count;
            }
            Ok(Ok(Decoded {
                width: columns,
                height: rows,
                rgb,
                thumbnail,
                srgb: false,
            }))
        }
    }
}

/// ImageIO, part of macOS since 10.13. It turns the picture as it is shown and draws it in sRGB. Tested on
/// macOS 26.6 arm64.
///
/// It is never asked for "the thumbnail if there is one" (`kCGImageSourceCreateThumbnailFromImageIfAbsent`): asked so,
/// it reduced the picture of a file with a large enough `thmb` item and did not say so, and FastTagger called the
/// result the thumbnail. The thumbnail is decoded as a file of its own instead, where it is the only
/// picture, so that [`Decoded::thumbnail`] is what was decoded.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod image_io {
    use super::{Decoded, Failure, Request, on_white, same_shape};
    use crate::thumbs::reduced;
    use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFNumber, CFType, CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, kCGColorSpaceSRGB,
    };
    use objc2_image_io::{
        CGImageSource, kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceCreateThumbnailWithTransform,
        kCGImageSourceThumbnailMaxPixelSize,
    };

    pub fn decode(request: &Request<'_>) -> Result<Decoded, Failure> {
        let (width, height) = reduced(request.shown, request.edge);
        let longer = width.max(height);
        // A thumbnail that does not decode, is smaller than asked or has another shape leaves the picture.
        if let Some(alone) = request.thumbnail
            && let Ok(thumbnail) = drawn(alone, longer, request.largest)
            && thumbnail.width.max(thumbnail.height) >= longer
            && same_shape((thumbnail.width, thumbnail.height), request.shown)
        {
            return Ok(Decoded {
                thumbnail: true,
                ..thumbnail
            });
        }
        drawn(request.bytes, longer, request.largest)
    }

    /// The picture of a HEIC, at most `longer` pixels on its longer side, turned as it is shown and drawn in sRGB
    /// on white.
    fn drawn(bytes: &[u8], longer: u32, largest: u64) -> Result<Decoded, Failure> {
        let refused = || Failure::Other("macOS cannot decode it".to_string());
        let data = CFData::from_bytes(bytes);
        // SAFETY: the source reads `data`, which it retains; the options are a dictionary of the documented keys
        // with values of their documented types.
        let image = unsafe {
            let source = CGImageSource::with_data(&data, None).ok_or_else(refused)?;
            let from = kCGImageSourceCreateThumbnailFromImageAlways;
            let size = CFNumber::new_i64(i64::from(longer));
            let yes = CFBoolean::new(true);
            let keys: [&CFType; 3] = [
                kCGImageSourceThumbnailMaxPixelSize.as_ref(),
                from.as_ref(),
                kCGImageSourceCreateThumbnailWithTransform.as_ref(),
            ];
            let values: [&CFType; 3] = [size.as_ref(), yes.as_ref(), yes.as_ref()];
            let options = CFDictionary::from_slices(&keys, &values);
            source
                .thumbnail_at_index(0, Some(options.as_opaque()))
                .ok_or_else(refused)?
        };
        let columns = CGImage::width(Some(&image));
        let rows = CGImage::height(Some(&image));
        let count = (columns as u64).saturating_mul(rows as u64);
        if columns == 0 || rows == 0 || count > largest {
            return Err(Failure::Other(format!("{columns} × {rows} pixels are too many")));
        }
        let mut rgba = vec![0u8; columns * rows * 4];
        let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).ok_or_else(refused)?;
        // SAFETY: the context draws into `rgba`, which has the size that it is told and outlives the context, which
        // is dropped at the end of this block.
        unsafe {
            let context = CGBitmapContextCreate(
                rgba.as_mut_ptr().cast(),
                columns,
                rows,
                8,
                columns * 4,
                Some(&space),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
            .ok_or_else(refused)?;
            let all = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(columns as f64, rows as f64));
            CGContext::set_rgb_fill_color(Some(&context), 1.0, 1.0, 1.0, 1.0);
            CGContext::fill_rect(Some(&context), all);
            CGContext::draw_image(Some(&context), all, Some(&image));
        }
        // On white, every pixel is opaque.
        let mut rgb = Vec::with_capacity(columns * rows * 3);
        on_white(&rgba, &mut rgb);
        Ok(Decoded {
            width: u32::try_from(columns).map_err(|_| refused())?,
            height: u32::try_from(rows).map_err(|_| refused())?,
            rgb,
            thumbnail: false,
            srgb: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thumbnail_must_have_the_shape_of_the_picture() {
        assert!(same_shape((320, 240), (4032, 3024)));
        assert!(same_shape((319, 240), (4032, 3024)));
        assert!(!same_shape((240, 320), (4032, 3024)), "not turned as the picture is");
        assert!(!same_shape((320, 320), (4032, 3024)));
    }

    #[test]
    fn a_lacking_decoder_is_asked_for_again_only_after_a_while() {
        let then = Instant::now();
        assert_eq!(still_lacking(None, then), None);
        let remembered = Some((Lacking::Hevc, then));
        assert_eq!(
            still_lacking(remembered, then + Duration::from_secs(29)),
            Some(Lacking::Hevc)
        );
        assert_eq!(still_lacking(remembered, then + ASK_AGAIN), None);
    }

    #[test]
    fn what_is_transparent_is_shown_on_white() {
        let mut rgb = Vec::new();
        on_white(&[10, 20, 30, 255, 10, 20, 30, 0, 0, 0, 0, 128], &mut rgb);
        assert_eq!(rgb, [10, 20, 30, 255, 255, 255, 127, 127, 127]);
    }
}
