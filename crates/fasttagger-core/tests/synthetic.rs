//! The synthetic JPEG generator (SPEC.md §17.8): what it writes is a valid JPEG for an independent
//! decoder and for the oracle, and a generated folder loads as a test corpus.

mod common;

use common::oracle::{Lane, Priority};
use fasttagger_core::commit::{MetadataBackend, Reading};
use fasttagger_core::model::TagId;
use fasttagger_core::native::NativeBackend;
use fasttagger_core::synth::{self, Coding, JpegSpec};
use fasttagger_core::thumbs;

/// Decodes to RGB with an independent decoder. (The same six files were also decoded with FFmpeg
/// and libvips while the generator was written: all three decoders give the same picture.)
fn decode_rgb(bytes: &[u8]) -> (usize, usize, Vec<u8>) {
    let mut decoder = jpeg_decoder::Decoder::new(bytes);
    let pixels = decoder.decode().expect("the synthetic JPEG decodes");
    let info = decoder.info().expect("the frame header was read");
    (usize::from(info.width), usize::from(info.height), pixels)
}

#[test]
fn every_coding_decodes_to_the_same_picture() {
    let mut reference: Option<Vec<u8>> = None;
    for coding in [Coding::Baseline, Coding::BaselineMultiScan, Coding::Progressive] {
        for restart_interval in [0, 7] {
            let spec = JpegSpec {
                width: 100,
                height: 60,
                seed: 5,
                coding,
                restart_interval,
                ..JpegSpec::default()
            };
            let (width, height, pixels) = decode_rgb(&synth::jpeg(&spec).unwrap());
            assert_eq!((width, height), (100, 60), "{coding:?}");
            assert_eq!(pixels.len(), 100 * 60 * 3);
            match &reference {
                None => reference = Some(pixels),
                Some(first) => assert!(
                    &pixels == first,
                    "{coding:?} with restart interval {restart_interval} differs"
                ),
            }
        }
    }
    // The picture is what the generator says it is: flat blocks, a brightness ramp to the right.
    let pixels = reference.unwrap();
    let pixel = |x: usize, y: usize| &pixels[(y * 100 + x) * 3..(y * 100 + x) * 3 + 3];
    let brightness = |x: usize, y: usize| pixel(x, y).iter().map(|c| u32::from(*c)).sum::<u32>();
    assert_eq!(pixel(16, 0), pixel(23, 7), "a block is one flat colour");
    assert!(brightness(96, 0) > brightness(16, 0), "brightness rises to the right");
}

#[test]
fn different_seeds_give_different_pictures() {
    let a = synth::jpeg(&JpegSpec {
        seed: 1,
        ..JpegSpec::default()
    })
    .unwrap();
    let b = synth::jpeg(&JpegSpec {
        seed: 2,
        ..JpegSpec::default()
    })
    .unwrap();
    assert!(decode_rgb(&a).2 != decode_rgb(&b).2);
}

#[test]
fn exiftool_validates_every_coding_and_reads_the_generated_keywords() {
    let Some(oracle) = common::oracle_for("what it says of generated pictures") else {
        return;
    };
    let supervisor = oracle.supervisor();
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        (Coding::Baseline, 0, "Baseline DCT, Huffman coding"),
        (Coding::Baseline, 3, "Baseline DCT, Huffman coding"),
        (Coding::BaselineMultiScan, 0, "Baseline DCT, Huffman coding"),
        (Coding::Progressive, 0, "Progressive DCT, Huffman coding"),
    ];
    for (i, (coding, restart_interval, process)) in cases.into_iter().enumerate() {
        let spec = JpegSpec {
            width: 120,
            height: 80,
            coding,
            restart_interval,
            segments: vec![
                synth::xmp_segment(&synth::xmp_packet(&["river", "øy & <fjell>"])).unwrap(),
                synth::iptc_segment(&["river", "delta"]).unwrap(),
            ],
            ..JpegSpec::default()
        };
        let path = dir.path().join(format!("case{i}.jpg"));
        std::fs::write(&path, synth::jpeg(&spec).unwrap()).unwrap();
        let response = supervisor
            .run(
                Lane::Read,
                Priority::Verification,
                [
                    "-j",
                    "-G1",
                    "-validate",
                    "-warning",
                    "-error",
                    "-ImageWidth",
                    "-ImageHeight",
                    "-EncodingProcess",
                ]
                .into_iter()
                .chain(["-XMP-dc:Subject", "-IPTC:Keywords"])
                .map(str::to_string)
                .chain([path.to_str().unwrap().to_string()])
                .collect(),
            )
            .unwrap();
        assert_eq!((response.status, response.stderr.as_str()), (0, ""), "{coding:?}");
        let json: serde_json::Value = serde_json::from_slice(&response.stdout).unwrap();
        let tags = &json[0];
        assert_eq!(tags["ExifTool:Validate"], "OK", "{coding:?}: {tags}");
        assert!(
            tags.get("ExifTool:Warning").is_none() && tags.get("ExifTool:Error").is_none(),
            "{tags}"
        );
        assert_eq!(
            (&tags["File:ImageWidth"], &tags["File:ImageHeight"]),
            (&120.into(), &80.into())
        );
        assert_eq!(tags["File:EncodingProcess"], process);
        assert_eq!(tags["XMP-dc:Subject"], serde_json::json!(["river", "øy & <fjell>"]));
        assert_eq!(tags["IPTC:Keywords"], serde_json::json!(["river", "delta"]));
    }
}

#[test]
fn a_generated_folder_loads_as_a_synthetic_corpus() {
    let dir = tempfile::tempdir().unwrap();
    let written = synth::write_folder(dir.path(), 250, 10).unwrap();
    let listing = thumbs::list_folder(dir.path()).unwrap();
    assert_eq!(listing.entries.len(), 250);
    let listed: Vec<_> = listing.entries.iter().map(|e| e.path.clone()).collect();
    assert_eq!(listed, written, "display order is the numeric order of the names");
    assert_eq!((listing.other_entries, listing.unreadable_entries), (0, 0));

    // Every file is read, and every tenth has keywords.
    let subject = TagId::new("XMP-dc", "Subject");
    let with_keywords = written.iter().filter(|photo| {
        let read = NativeBackend.read(&Reading::of(photo).unwrap()).unwrap();
        read.first(&subject).is_some()
    });
    assert_eq!(with_keywords.count(), 25);
}
