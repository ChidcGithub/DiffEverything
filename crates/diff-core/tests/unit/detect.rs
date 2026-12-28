//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn text_starting_with_image_or_font_tags_is_not_misclassified() {
    assert_eq!(
        detect_bytes("notes.txt", b"BMW is a car manufacturer\n"),
        FileKind::Text
    );
    assert_eq!(
        detect_bytes("notes.txt", b"true story, not a font\n"),
        FileKind::Text
    );
    assert_eq!(
        detect_bytes("notes.txt", b"typ1 is just a word here\n"),
        FileKind::Text
    );
}

#[test]
fn detects_common_formats() {
    assert_eq!(
        detect_bytes("a.png", b"\x89PNG\r\n\x1a\nrest"),
        FileKind::Image
    );
    assert_eq!(detect_bytes("a.json", b"{\"a\":1}"), FileKind::Json);
    assert_eq!(detect_bytes("a.pdf", b"%PDF-1.7"), FileKind::Pdf);
    assert_eq!(detect_bytes("a.zip", b"PK\x03\x04"), FileKind::Zip);
    assert_eq!(detect_bytes("a.docx", b"PK\x03\x04"), FileKind::Docx);
    assert_eq!(detect_bytes("a.xlsx", b"PK\x03\x04"), FileKind::Xlsx);
    assert_eq!(detect_bytes("a.pptx", b"PK\x03\x04"), FileKind::Pptx);
    assert_eq!(detect_bytes("a.rs", b"fn main() {}"), FileKind::Text);
    assert_eq!(detect_bytes("a.bin", &[0, 1, 2]), FileKind::Binary);
}

#[test]
fn detects_dot_email_extension_as_eml() {
    assert_eq!(
        detect_bytes(
            "a.email",
            b"From: a@example.com\nTo: b@example.com\nSubject: Hi\n\nHello\n"
        ),
        FileKind::Eml
    );
}

#[test]
fn detects_structured_and_tabular_formats() {
    assert_eq!(detect_bytes("a.yaml", b"name: x\n"), FileKind::Yaml);
    assert_eq!(detect_bytes("a.toml", b"name = 'x'\n"), FileKind::Toml);
    assert_eq!(detect_bytes("a.xml", b"<root/>"), FileKind::Xml);
    assert_eq!(
        detect_bytes("a.plist", b"<?xml version=\"1.0\"?><plist/>"),
        FileKind::Plist
    );
    assert_eq!(detect_bytes("a.plist", b"bplist00rest"), FileKind::Plist);
    assert_eq!(detect_bytes("a.pkl", b"\x80\x04rest"), FileKind::Pickle);
    assert_eq!(
        detect_bytes("model.pickle", b"\x80\x05rest"),
        FileKind::Pickle
    );
    assert_eq!(
        detect_bytes("binary-plist", b"bplist00rest"),
        FileKind::Plist
    );
    assert_eq!(detect_bytes("a.csv", b"a,b\n1,2\n"), FileKind::Csv);
    assert_eq!(detect_bytes("a.tsv", b"a\tb\n"), FileKind::Csv);
    assert_eq!(
        detect_bytes("a.ipynb", b"{\"cells\":[]}"),
        FileKind::Notebook
    );
    assert_eq!(detect_bytes("a.mp3", b"ID3"), FileKind::Audio);
}

#[test]
fn detects_archives() {
    assert_eq!(detect_bytes("a.tar", b"far away"), FileKind::Tar);
    assert_eq!(detect_bytes("a.tar.gz", b"\x1f\x8b"), FileKind::Tar);
    assert_eq!(detect_bytes("a.tgz", b"\x1f\x8b"), FileKind::Tar);
    assert_eq!(
        detect_bytes("a.tar.zst", b"\x28\xb5\x2f\xfd"),
        FileKind::Tar
    );
    assert_eq!(detect_bytes("a.tzst", b"\x28\xb5\x2f\xfd"), FileKind::Tar);
    assert_eq!(
        detect_bytes("a.log.zst", b"\x28\xb5\x2f\xfd"),
        FileKind::Zstd
    );
    assert_eq!(
        detect_bytes("archive.zst", b"\x28\xb5\x2f\xfd"),
        FileKind::Zstd
    );
    assert_eq!(detect_bytes("data.bz2", b"BZh9rest"), FileKind::Bzip2);
    assert_eq!(detect_bytes("data.xz", b"\xfd7zXZ\0rest"), FileKind::Xz);
    assert_eq!(
        detect_bytes("data.lz4", b"\x04\x22\x4d\x18rest"),
        FileKind::Lz4
    );
    assert_eq!(
        detect_bytes("a.tar.lz4", b"\x04\x22\x4d\x18rest"),
        FileKind::Tar
    );
    assert_eq!(
        detect_bytes("a.7z", b"7z\xbc\xaf\x27\x1c"),
        FileKind::SevenZip
    );
    assert_eq!(detect_bytes("a.deb", b"!<arch>\n"), FileKind::Deb);
    assert_eq!(detect_bytes("a.iso", b"CD001"), FileKind::Iso);
    assert_eq!(detect_bytes("a.cpio", b"070701rest"), FileKind::Cpio);
    assert_eq!(
        detect_bytes("a.rpm", b"\xed\xab\xee\xdbrest"),
        FileKind::Rpm
    );
}

#[test]
fn detects_python_lua_and_dotnet_formats() {
    assert_eq!(
        detect_bytes("unknown", &[0x03, 0xf3, 0x0d, 0x0a, 0, 0, 0, 0]),
        FileKind::Pyc
    );
    assert_eq!(
        detect_bytes("module.pyc", &[0xa7, 0x0d, 0x0d, 0x0a]),
        FileKind::Pyc
    );
    assert_eq!(
        detect_bytes("module.pyc", b"not valid bytecode"),
        FileKind::Pyc
    );
    assert_eq!(
        detect_bytes("unknown", b"\x1bLua\x54\x00rest"),
        FileKind::LuaBytecode
    );
    assert_eq!(
        detect_bytes("chunk.luac", b"anything"),
        FileKind::LuaBytecode
    );
    assert_eq!(detect_bytes("source.lua", b"print('hi')\n"), FileKind::Text);

    let dotnet = minimal_pe_with_cli(0x2000, 72);
    assert_eq!(
        detect_bytes("library.dll", &dotnet),
        FileKind::DotNetMetadata
    );
    assert_eq!(
        detect_bytes("program.exe", &dotnet),
        FileKind::DotNetMetadata
    );
    let native = minimal_pe_with_cli(0, 0);
    assert_eq!(detect_bytes("native.dll", &native), FileKind::Executable);
    assert_eq!(detect_bytes("native.exe", &native), FileKind::Executable);
}

#[test]
fn detects_dicom_fits_and_matlab_formats() {
    // DICOM Part 10 magic and structurally valid raw dataset fallback.
    let mut dicom = vec![0u8; 128];
    dicom.extend_from_slice(b"DICM");
    assert_eq!(detect_bytes("scan.dcm", &dicom), FileKind::Dicom);
    assert_eq!(detect_bytes("unknown", &dicom), FileKind::Dicom);
    let raw_implicit = [
        0x08, 0x00, 0x60, 0x00, 0x02, 0x00, 0x00, 0x00, b'C', b'T', 0x10, 0x00, 0x10, 0x00, 0x03,
        0x00, 0x00, 0x00, b'A', b'^', b'B',
    ];
    assert_eq!(detect_bytes("scan.dcm", &raw_implicit), FileKind::Dicom);
    assert_eq!(detect_bytes("scan.dicom", &raw_implicit), FileKind::Dicom);
    let raw_explicit = [
        0x08, 0x00, 0x60, 0x00, b'C', b'S', 0x02, 0x00, b'C', b'T', 0x10, 0x00, 0x10, 0x00, b'P',
        b'N', 0x02, 0x00, b'A', b'B',
    ];
    assert_eq!(detect_bytes("scan.dcm", &raw_explicit), FileKind::Dicom);
    assert_ne!(
        detect_bytes("scan.dcm", b"this is not a dicom dataset at all"),
        FileKind::Dicom
    );

    // FITS primary card magic and extension fallback with header validation.
    let mut fits_header = vec![b' '; 2880];
    fits_header[..8].copy_from_slice(b"SIMPLE  ");
    fits_header[8] = b'=';
    fits_header[29] = b'T';
    fits_header[80..83].copy_from_slice(b"END");
    assert_eq!(detect_bytes("image.fits", &fits_header), FileKind::Fits);
    assert_eq!(detect_bytes("unknown", &fits_header), FileKind::Fits);
    assert_eq!(detect_bytes("image.fit", &fits_header), FileKind::Fits);
    assert_eq!(detect_bytes("image.fts", &fits_header), FileKind::Fits);
    let mut lower_header = fits_header.clone();
    lower_header[..8].copy_from_slice(b"simple  ");
    assert_eq!(detect_bytes("image.fits", &lower_header), FileKind::Fits);
    assert_ne!(
        detect_bytes("image.fits", b"this is not a fits file"),
        FileKind::Fits
    );

    // MATLAB v5 header, v4 structural fallback and v7.3 HDF5 user block.
    let mut v5 = vec![0u8; 128];
    v5[..19].copy_from_slice(b"MATLAB 5.0 MAT-file");
    v5[124..126].copy_from_slice(&0x0100u16.to_le_bytes());
    v5[126..128].copy_from_slice(b"IM");
    assert_eq!(detect_bytes("unknown", &v5), FileKind::Matlab);
    assert_eq!(detect_bytes("data.mat", &v5), FileKind::Matlab);

    let mut v4 = Vec::new();
    for value in [0i32, 1, 2, 0, 2] {
        v4.extend_from_slice(&value.to_le_bytes());
    }
    v4.extend_from_slice(b"a\0");
    v4.extend_from_slice(&[0u8; 16]);
    assert_eq!(detect_bytes("data.mat", &v4), FileKind::Matlab);
    assert_ne!(
        detect_bytes("data.mat", b"not a MATLAB file"),
        FileKind::Matlab
    );

    let mut v73 = vec![0u8; 520];
    let v73_magic = b"MATLAB 7.3 MAT-file";
    v73[..v73_magic.len()].copy_from_slice(v73_magic);
    v73[126..128].copy_from_slice(b"IM");
    v73[512..520].copy_from_slice(b"\x89HDF\r\n\x1a\n");
    assert_eq!(detect_bytes("unknown", &v73), FileKind::Matlab);
    let mut plain_hdf5 = vec![0u8; 520];
    plain_hdf5[512..520].copy_from_slice(b"\x89HDF\r\n\x1a\n");
    assert_eq!(detect_bytes("unknown", &plain_hdf5), FileKind::Hdf5);
}

fn minimal_pe_with_cli(cli_rva: u32, cli_size: u32) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x180];
    bytes[0..2].copy_from_slice(b"MZ");
    bytes[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
    let coff = 0x84usize;
    bytes[coff..coff + 2].copy_from_slice(&0x14cu16.to_le_bytes());
    bytes[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
    bytes[coff + 16..coff + 18].copy_from_slice(&0xe0u16.to_le_bytes());
    let optional = 0x98usize;
    bytes[optional..optional + 2].copy_from_slice(&0x10bu16.to_le_bytes());
    bytes[optional + 92..optional + 96].copy_from_slice(&16u32.to_le_bytes());
    let cli_dir = optional + 96 + 14 * 8;
    bytes[cli_dir..cli_dir + 4].copy_from_slice(&cli_rva.to_le_bytes());
    bytes[cli_dir + 4..cli_dir + 8].copy_from_slice(&cli_size.to_le_bytes());
    bytes
}

#[test]
fn detects_legacy_ole_formats_by_extension_and_streams() {
    assert_eq!(detect_bytes("a.msg", b"junk"), FileKind::Msg);
    assert_eq!(detect_bytes("a.msi", b"junk"), FileKind::Msi);
    assert_eq!(detect_bytes("a.doc", b"junk"), FileKind::LegacyDoc);
    assert_eq!(detect_bytes("a.ppt", b"junk"), FileKind::LegacyPpt);
    assert_eq!(detect_bytes("a.docx", b"PK\x03\x04"), FileKind::Docx);
    assert_eq!(detect_bytes("a.xlsx", b"PK\x03\x04"), FileKind::Xlsx);
    assert_eq!(detect_bytes("a.pptx", b"PK\x03\x04"), FileKind::Pptx);

    let msg = crate::diff::cfb::tests::build_cfb(&[
        ("__properties_version1.0", &[0u8; 32]),
        ("__substg1.0_0037001F", &[0u8; 4]),
    ]);
    assert_eq!(detect_bytes("message-bin", &msg), FileKind::Msg);
    let doc = crate::diff::cfb::tests::build_cfb(&[("WordDocument", &[0u8; 32])]);
    assert_eq!(detect_bytes("document-bin", &doc), FileKind::LegacyDoc);
    let ppt = crate::diff::cfb::tests::build_cfb(&[("PowerPoint Document", &[0u8; 32])]);
    assert_eq!(detect_bytes("slides-bin", &ppt), FileKind::LegacyPpt);
    let msi = crate::diff::cfb::tests::build_cfb(&[
        ("_StringPool", &[0u8; 16]),
        ("_StringData", &[0u8; 16]),
    ]);
    assert_eq!(detect_bytes("installer-bin", &msi), FileKind::Msi);
    let generic = crate::diff::cfb::tests::build_cfb(&[("Other", b"value")]);
    assert_eq!(detect_bytes("generic-bin", &generic), FileKind::Binary);
}

#[test]
fn extensionless_utf8_is_text() {
    assert_eq!(detect_bytes("README", b"hello\nworld\n"), FileKind::Text);
}

#[test]
fn detects_extended_semantic_compression_and_media_formats() {
    assert_eq!(
        detect_bytes("data.jsonl", b"{\"a\":1}\n"),
        FileKind::JsonLines
    );
    assert_eq!(
        detect_bytes("data.ndjson", b"{\"a\":1}\n"),
        FileKind::JsonLines
    );
    assert_eq!(
        detect_bytes("app.properties", b"a=1\n"),
        FileKind::Properties
    );
    assert_eq!(detect_bytes(".env", b"KEY=value\n"), FileKind::Properties);
    assert_eq!(
        detect_bytes("captions.srt", b"1\n00:00:00,000 --> 00:00:01,000\nhi\n"),
        FileKind::Subtitle
    );
    assert_eq!(detect_bytes("notes.md", b"# title\n"), FileKind::Markdown);
    assert_eq!(
        detect_bytes("data.bson", b"\x05\x00\x00\x00\x00"),
        FileKind::Bson
    );
    assert_eq!(detect_bytes("main.tf", b"locals {}\n"), FileKind::Hcl);
    assert_eq!(
        detect_bytes("song.mid", b"MThd\x00\x00\x00\x06"),
        FileKind::Midi
    );
    assert_eq!(
        detect_bytes("unknown", b"MThd\x00\x00\x00\x06"),
        FileKind::Midi
    );
    assert_eq!(detect_bytes("array.npy", b"\x93NUMPY"), FileKind::Numpy);
    assert_eq!(
        detect_bytes("model.safetensors", b"{}"),
        FileKind::Safetensors
    );
    assert_eq!(
        detect_bytes("model.gguf", b"GGUF\x03\x00\x00\x00"),
        FileKind::Gguf
    );
    assert_eq!(detect_bytes("model.onnx", b"\x08\x07"), FileKind::Onnx);
    assert_eq!(
        detect_bytes(
            "unknown",
            b"-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n"
        ),
        FileKind::Certificate
    );
    assert_eq!(
        detect_bytes("cert.crt", b"\x30\x82\x01\x00"),
        FileKind::Certificate
    );
    assert_eq!(
        detect_bytes("unknown", b"\xff\x06\x00\x00sNaPpYrest"),
        FileKind::Snappy
    );
    assert_eq!(detect_bytes("archive.sz", b"anything"), FileKind::Snappy);
    assert_eq!(detect_bytes("archive.lzma", b"anything"), FileKind::Lzma);
    assert_eq!(
        detect_bytes("unknown", b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0"),
        FileKind::Pdb
    );
    assert_eq!(
        detect_bytes(
            "unknown",
            b"Microsoft C/C++ program database 2.00\r\n\x1aJG\0\0"
        ),
        FileKind::Pdb
    );
    assert_eq!(detect_bytes("symbols.pdb", b"not a pdb"), FileKind::Pdb);
}

#[test]
fn xml_magic_is_detected() {
    assert_eq!(
        detect_bytes("unknown", b"<?xml version=\"1.0\"?><root/>"),
        FileKind::Xml
    );
}

#[test]
fn detect_file_keeps_content_kind_for_unknown_names() {
    let dir = tempfile::tempdir().unwrap();
    let unknown_text = dir.path().join("notes.unknownext");
    std::fs::write(&unknown_text, b"hello world\n").unwrap();
    assert_eq!(detect_file(&unknown_text), FileKind::Text);

    let extensionless = dir.path().join("README");
    std::fs::write(&extensionless, "hi\n").unwrap();
    assert_eq!(detect_file(&extensionless), FileKind::Text);

    let unknown_binary = dir.path().join("blob.unknownext");
    std::fs::write(&unknown_binary, [0u8, 1, 2, 3]).unwrap();
    assert_eq!(detect_file(&unknown_binary), FileKind::Binary);
}

#[test]
fn detects_disk_image_container_formats() {
    assert_eq!(detect_bytes("unknown", b"MSWIM\0\0\0"), FileKind::Wim);
    assert_eq!(detect_bytes("image.esd", b"anything"), FileKind::Wim);
    assert_eq!(detect_bytes("unknown", b"conectix"), FileKind::Vhd);
    assert_eq!(detect_bytes("disk.vhd", b"anything"), FileKind::Vhd);
    assert_eq!(detect_bytes("unknown", b"vhdxfile"), FileKind::Vhdx);
    assert_eq!(detect_bytes("unknown", b"KDMV"), FileKind::Vmdk);
    assert_eq!(detect_bytes("unknown", b"QFI\xfb"), FileKind::Qcow2);
    assert_eq!(
        detect_bytes("unknown", &[0x3a, 0xff, 0x26, 0xed]),
        FileKind::AndroidSparse
    );
    let mut erofs = vec![0u8; 1028];
    erofs[1024..1028].copy_from_slice(b"\xe2\xe1\xf5\xe0");
    assert_eq!(detect_bytes("unknown", &erofs), FileKind::Erofs);
}

#[test]
fn detects_udf_exfat_and_android_lp_magic_and_extensions() {
    // exFAT boot sector: OEM + 55AA + sane BPB, detected without extension.
    let mut exfat = vec![0u8; 512];
    exfat[0] = 0xeb;
    exfat[1] = 0x76;
    exfat[2] = 0x90;
    exfat[3..11].copy_from_slice(b"EXFAT   ");
    exfat[72..80].copy_from_slice(&64u64.to_le_bytes());
    exfat[80..84].copy_from_slice(&24u32.to_le_bytes());
    exfat[84..88].copy_from_slice(&1u32.to_le_bytes());
    exfat[88..92].copy_from_slice(&25u32.to_le_bytes());
    exfat[92..96].copy_from_slice(&16u32.to_le_bytes());
    exfat[96..100].copy_from_slice(&2u32.to_le_bytes());
    exfat[104..106].copy_from_slice(&0x0100u16.to_le_bytes());
    exfat[108] = 9;
    exfat[109] = 1;
    exfat[110] = 1;
    exfat[112] = 0xff;
    exfat[510..512].copy_from_slice(&0xaa55u16.to_le_bytes());
    assert_eq!(detect_bytes("unknown", &exfat), FileKind::Exfat);
    assert_eq!(detect_bytes("disk.exfat", &exfat), FileKind::Exfat);
    assert_eq!(
        detect_bytes("disk.exfat", b"not an exfat boot"),
        FileKind::Exfat
    );
    let mut bad_exfat = exfat.clone();
    bad_exfat[3..11].copy_from_slice(b"NOTEXFAT");
    assert_eq!(detect_bytes("blob", &bad_exfat), FileKind::Binary);

    // UDF Volume Recognition Sequence at sector 16 (2048-byte blocks).
    let mut udf = vec![0u8; 19 * 2048];
    for (sector, ident) in [
        (16usize, b"BEA01"),
        (17usize, b"NSR02"),
        (18usize, b"TEA01"),
    ] {
        let base = sector * 2048;
        udf[base + 1..base + 6].copy_from_slice(ident);
        udf[base + 6] = 1;
    }
    assert_eq!(detect_bytes("unknown", &udf), FileKind::Udf);
    assert_eq!(detect_bytes("disc.udf", &udf), FileKind::Udf);
    assert_eq!(detect_bytes("disc.udf", b"not a udf image"), FileKind::Udf);
    let mut incomplete_vrs = vec![0u8; 19 * 2048];
    incomplete_vrs[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"BEA01");
    assert_eq!(detect_bytes("blob", &incomplete_vrs), FileKind::Binary);

    // Android LP geometry at offset 4096 (little-endian magic + SHA-256).
    use sha2::Digest as _;
    let mut lp = vec![0u8; 4096 + 128];
    let geometry = &mut lp[4096..4096 + 52];
    geometry[0..4].copy_from_slice(&0x616c_4467u32.to_le_bytes());
    geometry[4..8].copy_from_slice(&52u32.to_le_bytes());
    geometry[40..44].copy_from_slice(&4096u32.to_le_bytes());
    geometry[44..48].copy_from_slice(&1u32.to_le_bytes());
    geometry[48..52].copy_from_slice(&4096u32.to_le_bytes());
    let digest = sha2::Sha256::digest(&*geometry);
    geometry[8..40].copy_from_slice(&digest);
    assert_eq!(detect_bytes("unknown", &lp), FileKind::AndroidLp);
    assert_eq!(
        detect_bytes("disk.lp", b"not lp metadata"),
        FileKind::AndroidLp
    );
    assert_eq!(
        detect_bytes("super.img", b"not lp metadata"),
        FileKind::AndroidLp
    );
    assert_eq!(
        detect_bytes("old.super.img", b"not lp metadata"),
        FileKind::AndroidLp
    );
    let mut bad_lp_geometry = lp.clone();
    bad_lp_geometry[4096 + 8] ^= 0xff;
    assert_eq!(detect_bytes("blob", &bad_lp_geometry), FileKind::Binary);

    // Detection ordering does not shadow Android sparse or FAT magic.
    assert_eq!(
        detect_bytes("system.img", &[0x3a, 0xff, 0x26, 0xed]),
        FileKind::AndroidSparse
    );
}

#[test]
fn detects_ext4_magic_beyond_512_byte_header() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("disk-image");
    let mut bytes = vec![0u8; 1082];
    bytes[1080] = 0x53;
    bytes[1081] = 0xEF;
    std::fs::write(&image, &bytes).unwrap();
    assert_eq!(detect_file(&image), FileKind::Ext4);
}

#[test]
fn detects_utf16_text_with_and_without_bom() {
    let mut le_bom = vec![0xFF, 0xFE];
    let mut le_plain = Vec::new();
    for unit in "hello\nworld\n".encode_utf16() {
        le_bom.extend_from_slice(&unit.to_le_bytes());
        le_plain.extend_from_slice(&unit.to_le_bytes());
    }
    assert!(looks_like_text(&le_bom));
    assert_eq!(detect_bytes("notes.unknown", &le_bom), FileKind::Text);
    assert!(looks_like_text(&le_plain));
    assert_eq!(detect_bytes("notes.unknown", &le_plain), FileKind::Text);

    let mut be_bom = vec![0xFE, 0xFF];
    let mut be_plain = Vec::new();
    for unit in "hello\nworld\n".encode_utf16() {
        be_bom.extend_from_slice(&unit.to_be_bytes());
        be_plain.extend_from_slice(&unit.to_be_bytes());
    }
    assert!(looks_like_text(&be_bom));
    assert_eq!(detect_bytes("notes.unknown", &be_bom), FileKind::Text);
    assert!(looks_like_text(&be_plain));
    assert_eq!(detect_bytes("notes.unknown", &be_plain), FileKind::Text);

    // Odd lengths, unpaired surrogates and control-heavy UTF-16 are binary.
    assert!(!looks_like_text(&[b'h', 0, b'i', 0, 0]));
    let mut unpaired_surrogate = Vec::new();
    for _ in 0..10 {
        unpaired_surrogate.extend_from_slice(&[b'a', 0]);
    }
    unpaired_surrogate.extend_from_slice(&[0x00, 0xD8]);
    assert!(!looks_like_text(&unpaired_surrogate));
    assert!(!looks_like_text(&[0x04, 0x00, 0x05, 0x00]));
}

#[test]
fn control_bytes_are_binary_but_whitespace_and_ansi_escapes_are_text() {
    assert_eq!(detect_bytes("blob", &[1, 2, 3, 4]), FileKind::Binary);
    assert_eq!(detect_bytes("blob", &[0x7f, b'a', b'b']), FileKind::Binary);
    assert_eq!(detect_bytes("blob", b"hello\0world"), FileKind::Binary);
    assert_eq!(detect_bytes("blob", b"a\tb\r\nc\x0c\x0b"), FileKind::Text);
    assert_eq!(
        detect_bytes("blob", b"\x1b[31mred\x1b[0m\n"),
        FileKind::Text
    );
}

fn ftyp(major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
    let size = 16 + compatible.len() * 4;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&(size as u32).to_be_bytes());
    bytes.extend_from_slice(b"ftyp");
    bytes.extend_from_slice(major);
    bytes.extend_from_slice(&[0, 0, 0, 0]);
    for brand in compatible {
        bytes.extend_from_slice(*brand);
    }
    bytes
}

#[test]
fn distinguishes_image_audio_and_video_ftyp_brands() {
    let avif = ftyp(b"avif", &[b"mif1"]);
    assert_eq!(detect_bytes("unknown", &avif), FileKind::Image);
    assert_eq!(detect_bytes("photo.avif", &avif), FileKind::Image);
    let compat_avif = ftyp(b"mif1", &[b"avif"]);
    assert_eq!(detect_bytes("unknown", &compat_avif), FileKind::Image);
    let heic = ftyp(b"heic", &[b"mif1", b"heic"]);
    assert_eq!(detect_bytes("unknown", &heic), FileKind::Image);
    assert_eq!(
        detect_bytes("photo.heic", b"not an ftyp box"),
        FileKind::Image
    );
    let m4a = ftyp(b"M4A ", &[b"isom"]);
    assert_eq!(detect_bytes("unknown", &m4a), FileKind::Audio);
    let mp4 = ftyp(b"isom", &[b"isom", b"mp41"]);
    assert_eq!(detect_bytes("unknown", &mp4), FileKind::Video);
}

#[test]
fn detects_extended_magic_and_rejects_text_lookalikes() {
    assert_eq!(
        detect_bytes("archive", b"7z\xbc\xaf\x27\x1c\x00\x04"),
        FileKind::SevenZip
    );
    assert_eq!(detect_bytes("archive", b"BZh9rest"), FileKind::Bzip2);
    assert_eq!(
        detect_bytes("notes.txt", b"BZh is not a block size\n"),
        FileKind::Text
    );
    assert_eq!(
        detect_bytes("idx", b"DIRC\x00\x00\x00\x02rest"),
        FileKind::GitIndex
    );
    assert_eq!(
        detect_bytes("notes.txt", b"DIRECTORY listing\n"),
        FileKind::Text
    );
    assert_eq!(detect_bytes("data", b"ORC\x11rest"), FileKind::Orc);
    assert_eq!(
        detect_bytes("notes.txt", b"ORCHESTRA plays\n"),
        FileKind::Text
    );
    assert_eq!(
        detect_bytes("binary", b"\xbf\xba\xfe\xca\x00\x00\x00\x01"),
        FileKind::Executable
    );

    assert_eq!(
        detect_bytes("unknown", b"RIFF\x24\x7d\x00\x00WAVEfmt "),
        FileKind::Audio
    );
    assert_eq!(
        detect_bytes("unknown", b"RIFF\x10\x00\x00\x00AVI LIST"),
        FileKind::Video
    );
    assert_eq!(
        detect_bytes("unknown", b"fLaC\x00\x00\x00\x22"),
        FileKind::Audio
    );
    assert_eq!(
        detect_bytes("unknown", b"OggS\x00\x02rest"),
        FileKind::Audio
    );
    assert_eq!(
        detect_bytes("unknown", b"FORM\x00\x00\x00\x04AIFF"),
        FileKind::Audio
    );
    assert_eq!(
        detect_bytes("unknown", b"ID3\x04\x00\x00\x00\x00\x00\x00"),
        FileKind::Audio
    );
    assert_eq!(
        detect_bytes("notes.txt", b"ID3 tags are metadata\n"),
        FileKind::Text
    );
}

#[test]
fn detects_xml_with_utf8_or_utf16_bom() {
    assert_eq!(
        detect_bytes("unknown", b"\xef\xbb\xbf<?xml version=\"1.0\"?><root/>"),
        FileKind::Xml
    );
    let mut le = vec![0xFF, 0xFE];
    let mut be = vec![0xFE, 0xFF];
    for unit in "<?xml version=\"1.0\"?><root/>".encode_utf16() {
        le.extend_from_slice(&unit.to_le_bytes());
        be.extend_from_slice(&unit.to_be_bytes());
    }
    assert_eq!(detect_bytes("unknown", &le), FileKind::Xml);
    assert_eq!(detect_bytes("unknown", &be), FileKind::Xml);
}

#[test]
fn detects_columnar_and_data_store_formats() {
    assert_eq!(
        detect_bytes("a.arrow", b"ARROW1\0\0rest"),
        FileKind::ArrowIpc
    );
    assert_eq!(
        detect_bytes("a.arrow", b"not really arrow"),
        FileKind::ArrowIpc
    );
    assert_eq!(
        detect_bytes("a.h5", b"\x89HDF\r\n\x1a\nrest"),
        FileKind::Hdf5
    );
    let mut user_block = vec![0u8; 512];
    user_block.extend_from_slice(b"\x89HDF\r\n\x1a\nrest");
    assert_eq!(detect_bytes("blob.bin", &user_block), FileKind::Hdf5);

    let mut duck = vec![0u8; 64];
    duck[8..12].copy_from_slice(b"DUCK");
    assert_eq!(detect_bytes("legacy.db", &duck), FileKind::DuckDb);
    assert_eq!(detect_bytes("a.duckdb", b"anything"), FileKind::DuckDb);

    assert_eq!(
        detect_bytes("dump.rdb", b"REDIS0011rest"),
        FileKind::RedisRdb
    );
    assert_eq!(
        detect_bytes("notes.txt", b"REDIS is a database"),
        FileKind::Text
    );
    assert_eq!(detect_bytes("notes.txt", b"REDISxxxxrest"), FileKind::Text);

    // LMDB 64-bit meta page header: page 0, P_META flags, magic/version/page size.
    let mut lmdb = vec![0u8; 512];
    lmdb[10..12].copy_from_slice(&8u16.to_le_bytes());
    lmdb[16..20].copy_from_slice(&0xBEEF_C0DEu32.to_le_bytes());
    lmdb[20..24].copy_from_slice(&1u32.to_le_bytes());
    lmdb[40..44].copy_from_slice(&4096u32.to_le_bytes());
    assert_eq!(detect_bytes("data.mdb", &lmdb), FileKind::Lmdb);
    let mut bad_lmdb = lmdb.clone();
    bad_lmdb[20..24].copy_from_slice(&2u32.to_le_bytes());
    assert_ne!(detect_bytes("data.mdb", &bad_lmdb), FileKind::Lmdb);

    // Berkeley DB btree meta page magic/version/page size/type at offset 12.
    let mut bdb = vec![0u8; 512];
    bdb[12..16].copy_from_slice(&0x0005_3162u32.to_le_bytes());
    bdb[16..20].copy_from_slice(&9u32.to_le_bytes());
    bdb[20..24].copy_from_slice(&512u32.to_le_bytes());
    bdb[25] = 9;
    assert_eq!(detect_bytes("legacy.db", &bdb), FileKind::BerkeleyDb);
    let mut bad_bdb = bdb.clone();
    bad_bdb[16..20].copy_from_slice(&0u32.to_le_bytes());
    assert_ne!(detect_bytes("legacy.db", &bad_bdb), FileKind::BerkeleyDb);
}

#[test]
fn detects_rocksdb_sstables_by_tail_magic_and_extension() {
    let sst_magic = 0x88e2_41b7_85f4_cff7u64.to_le_bytes();
    let legacy_magic = 0xdb47_7524_8b80_fb57u64.to_le_bytes();
    let mut sst = b"block-prefix".to_vec();
    sst.extend_from_slice(&sst_magic);
    let mut legacy = b"legacy-prefix".to_vec();
    legacy.extend_from_slice(&legacy_magic);

    assert_eq!(
        detect_bytes("archive.sst", b"anything"),
        FileKind::RocksDbSstable
    );
    assert_eq!(
        detect_bytes("archive.ldb", b"anything"),
        FileKind::RocksDbSstable
    );
    assert_eq!(detect_bytes("unknown.bin", &sst), FileKind::RocksDbSstable);
    assert_eq!(
        detect_bytes("unknown.bin", &legacy),
        FileKind::RocksDbSstable
    );
    assert_eq!(
        detect_bytes("data.db", b"SQLite format 3\0rest"),
        FileKind::Sqlite
    );
    let mut bdb = vec![0u8; 512];
    bdb[12..16].copy_from_slice(&0x0005_3162u32.to_le_bytes());
    bdb[16..20].copy_from_slice(&9u32.to_le_bytes());
    bdb[20..24].copy_from_slice(&512u32.to_le_bytes());
    bdb[25] = 9;
    assert_eq!(detect_bytes("legacy.db", &bdb), FileKind::BerkeleyDb);

    let dir = tempfile::tempdir().unwrap();
    let small_path = dir.path().join("renamed.dat");
    let mut small = vec![0u8; 64];
    small.extend_from_slice(&sst_magic);
    std::fs::write(&small_path, &small).unwrap();
    assert_eq!(detect_file(&small_path), FileKind::RocksDbSstable);

    // Tail magic is read even when the header window does not include EOF.
    let large_path = dir.path().join("large.dat");
    let mut large = vec![0u8; 5000];
    large.extend_from_slice(&sst_magic);
    std::fs::write(&large_path, &large).unwrap();
    assert_eq!(detect_file(&large_path), FileKind::RocksDbSstable);

    let mut sqlite = b"SQLite format 3\0".to_vec();
    sqlite.resize(1000, 0);
    let sqlite_path = dir.path().join("plain.db");
    std::fs::write(&sqlite_path, &sqlite).unwrap();
    assert_eq!(detect_file(&sqlite_path), FileKind::Sqlite);
}

#[test]
fn detects_open_ssh_keys_with_authorized_keys_options() {
    const BLOB: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
    assert_eq!(
        detect_bytes(
            "authorized_keys",
            format!("ssh-ed25519 {BLOB} user@host\n").as_bytes()
        ),
        FileKind::SshPublicKey
    );
    assert_eq!(
        detect_bytes(
            "authorized_keys",
            format!("\n \nfrom=\"192.0.2.1\",no-port-forwarding ssh-ed25519 {BLOB} user@host\n")
                .as_bytes()
        ),
        FileKind::SshPublicKey
    );
    assert_eq!(
        detect_bytes(
            "authorized_keys",
            format!("restrict,command=\"echo hi\" ssh-rsa {BLOB} comment\n").as_bytes()
        ),
        FileKind::SshPublicKey
    );
    assert_eq!(
        detect_bytes("notes.txt", b"ssh-ed25519 is an OpenSSH key type\n"),
        FileKind::Text
    );
}

fn minimal_fat_boot(with_label: bool) -> Vec<u8> {
    let mut boot = vec![0u8; 512];
    boot[0] = 0xeb;
    boot[1] = 0x3c;
    boot[2] = 0x90;
    boot[3..11].copy_from_slice(b"MSDOS5.0");
    boot[11..13].copy_from_slice(&512u16.to_le_bytes());
    boot[13] = 1;
    boot[14..16].copy_from_slice(&1u16.to_le_bytes());
    boot[16] = 1;
    boot[17..19].copy_from_slice(&16u16.to_le_bytes());
    boot[19..21].copy_from_slice(&16u16.to_le_bytes());
    boot[21] = 0xf8;
    boot[22..24].copy_from_slice(&1u16.to_le_bytes());
    boot[38] = 0x29;
    if with_label {
        boot[54..62].copy_from_slice(b"FAT12   ");
    }
    boot[510] = 0x55;
    boot[511] = 0xaa;
    boot
}

fn minimal_ntfs_boot() -> Vec<u8> {
    let mut boot = vec![0u8; 512];
    boot[0] = 0xeb;
    boot[1] = 0x52;
    boot[2] = 0x90;
    boot[3..11].copy_from_slice(b"NTFS    ");
    boot[11..13].copy_from_slice(&512u16.to_le_bytes());
    boot[13] = 1;
    boot[21] = 0xf8;
    boot[24..26].copy_from_slice(&63u16.to_le_bytes());
    boot[26..28].copy_from_slice(&255u16.to_le_bytes());
    boot[40..48].copy_from_slice(&100u64.to_le_bytes());
    boot[48..56].copy_from_slice(&4u64.to_le_bytes());
    boot[56..64].copy_from_slice(&8u64.to_le_bytes());
    boot[64] = 0xf6;
    boot[68] = 1;
    boot[510] = 0x55;
    boot[511] = 0xaa;
    boot
}

fn minimal_hfs_plus() -> Vec<u8> {
    let mut image = vec![0u8; 4096];
    let header = 1024usize;
    image[header..header + 2].copy_from_slice(&0x482bu16.to_be_bytes());
    image[header + 2..header + 4].copy_from_slice(&4u16.to_be_bytes());
    image[header + 40..header + 44].copy_from_slice(&512u32.to_be_bytes());
    image[header + 44..header + 48].copy_from_slice(&8u32.to_be_bytes());
    image[header + 48..header + 52].copy_from_slice(&4u32.to_be_bytes());
    // Allocation fork: logical size = total blocks * block size, one extent.
    image[header + 112..header + 120].copy_from_slice(&4096u64.to_be_bytes());
    image[header + 124..header + 128].copy_from_slice(&8u32.to_be_bytes());
    image[header + 128..header + 132].copy_from_slice(&0u32.to_be_bytes());
    image[header + 132..header + 136].copy_from_slice(&8u32.to_be_bytes());
    image
}

#[test]
fn detects_rar_and_filesystem_image_magic() {
    assert_eq!(
        detect_bytes("archive", b"Rar!\x1a\x07\x00rest"),
        FileKind::Rar
    );
    assert_eq!(
        detect_bytes("archive", b"Rar!\x1a\x07\x01\x00rest"),
        FileKind::Rar
    );
    assert_eq!(detect_bytes("archive.rar", b"not rar"), FileKind::Rar);
    assert_eq!(detect_bytes("disk.fat", b"anything"), FileKind::Fat);
    assert_eq!(detect_bytes("disk.ntfs", b"anything"), FileKind::Ntfs);
    assert_eq!(detect_bytes("disk.hfs", b"anything"), FileKind::Hfs);

    let fat = minimal_fat_boot(true);
    assert_eq!(detect_bytes("disk.img", &fat), FileKind::Fat);
    assert_eq!(detect_bytes("disk.unknownext", &fat), FileKind::Fat);
    let fat_no_label = minimal_fat_boot(false);
    assert_eq!(detect_bytes("disk.img", &fat_no_label), FileKind::Fat);
    assert_eq!(
        detect_bytes("disk.unknownext", &fat_no_label),
        FileKind::Binary
    );

    let ntfs = minimal_ntfs_boot();
    assert_eq!(detect_bytes("disk.img", &ntfs), FileKind::Ntfs);
    assert_eq!(detect_bytes("disk.unknownext", &ntfs), FileKind::Ntfs);

    let hfs_plus = minimal_hfs_plus();
    assert_eq!(detect_bytes("disk.img", &hfs_plus), FileKind::Hfs);
    assert_eq!(detect_bytes("disk.unknownext", &hfs_plus), FileKind::Hfs);
}

#[test]
fn filesystem_detection_rejects_lookalikes_and_bad_geometry() {
    let mut bad_fat = minimal_fat_boot(true);
    bad_fat[13] = 3; // not a power of two
    assert_eq!(detect_bytes("disk.img", &bad_fat), FileKind::Binary);

    let mut bad_ntfs = minimal_ntfs_boot();
    bad_ntfs[4] = b'X';
    assert_eq!(detect_bytes("disk.img", &bad_ntfs), FileKind::Binary);

    let mut bogus_hfs = vec![0u8; 4096];
    bogus_hfs[1024..1026].copy_from_slice(&0x482bu16.to_be_bytes());
    bogus_hfs[1026..1028].copy_from_slice(&4u16.to_be_bytes());
    assert_eq!(detect_bytes("disk.img", &bogus_hfs), FileKind::Binary);

    assert_eq!(
        detect_bytes("notes.txt", b"Rar! is not a signature\n"),
        FileKind::Text
    );
}

#[test]
fn detects_photoshop_openraster_and_openexr_formats() {
    assert_eq!(detect_bytes("blob", b"8BPS\x00\x01rest"), FileKind::Psd);
    assert_eq!(
        detect_bytes("drawing.psd", b"8BPS\x00\x01rest"),
        FileKind::Psd
    );
    assert_eq!(
        detect_bytes("drawing.psb", b"8BPS\x00\x02rest"),
        FileKind::Psd
    );
    assert_ne!(detect_bytes("blob", b"8BPS\x00\x03rest"), FileKind::Psd);
    assert_eq!(
        detect_bytes("layer.exr", &[0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0]),
        FileKind::Exr
    );
    assert_eq!(
        detect_bytes("scan", &[0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0]),
        FileKind::Exr
    );
    assert_eq!(
        detect_bytes("picture.ora", b"PK\x03\x04not-actually-read"),
        FileKind::Ora
    );
    let mut ora_zip = b"PK\x03\x04\x00\x00".to_vec();
    ora_zip.extend_from_slice(b"mimetypeimage/openraster");
    assert_eq!(detect_bytes("unknown", &ora_zip), FileKind::Ora);
    assert_eq!(
        detect_bytes("unknown", b"PK\x03\x04ordinary-zip-entry"),
        FileKind::Zip
    );
    for (ext, kind) in [
        ("psd", FileKind::Psd),
        ("psb", FileKind::Psd),
        ("ora", FileKind::Ora),
        ("exr", FileKind::Exr),
    ] {
        assert_eq!(
            detect_bytes(&format!("file.{ext}"), b"plain text bytes"),
            kind
        );
    }
}

#[test]
fn detects_xps_oxps_and_visio_packages_but_not_generic_zip() {
    for (ext, kind) in [
        ("xps", FileKind::Xps),
        ("oxps", FileKind::Xps),
        ("vsdx", FileKind::Visio),
        ("vsdm", FileKind::Visio),
    ] {
        assert_eq!(
            detect_bytes(&format!("file.{ext}"), b"PK\x03\x04plain"),
            kind
        );
        assert_eq!(
            detect_bytes(&format!("file.{ext}"), b"plain text bytes"),
            kind
        );
    }

    let mut xps_zip = b"PK\x03\x04\x00\x00".to_vec();
    xps_zip.extend_from_slice(b"[Content_Types].xmlFixedDocumentSequence.fdseq");
    assert_eq!(detect_bytes("unknown", &xps_zip), FileKind::Xps);

    let mut xps_page_zip = b"PK\x03\x04\x00\x00".to_vec();
    xps_page_zip.extend_from_slice(b"[Content_Types].xmlDocuments/1/Pages/1.fxml");
    assert_eq!(detect_bytes("unknown", &xps_page_zip), FileKind::Xps);

    let mut oxps_zip = b"PK\x03\x04\x00\x00".to_vec();
    oxps_zip.extend_from_slice(b"http://schemas.openxps.org/oxps/v1.0");
    assert_eq!(detect_bytes("unknown", &oxps_zip), FileKind::Xps);

    let mut visio_zip = b"PK\x03\x04\x00\x00".to_vec();
    visio_zip.extend_from_slice(b"[Content_Types].xmlvisio/document.xmlvisio/pages/pages.xml");
    assert_eq!(detect_bytes("unknown", &visio_zip), FileKind::Visio);

    let mut opc_only = b"PK\x03\x04\x00\x00".to_vec();
    opc_only.extend_from_slice(b"[Content_Types].xmlword/document.xml");
    assert_eq!(detect_bytes("unknown", &opc_only), FileKind::Zip);

    assert_eq!(
        detect_bytes("unknown", b"PK\x03\x04ordinary-zip-entry"),
        FileKind::Zip
    );
}

#[test]
fn detects_pytorch_tflite_and_flatbuffers_formats() {
    let fake_zip = |entry: &str| {
        let mut bytes = vec![0u8; 30];
        bytes[0..4].copy_from_slice(b"PK\x03\x04");
        bytes[26..28].copy_from_slice(&(entry.len() as u16).to_le_bytes());
        bytes.extend_from_slice(entry.as_bytes());
        bytes
    };

    let pytorch = fake_zip("archive/data.pkl");
    assert_eq!(detect_bytes("model.pt", &pytorch), FileKind::PyTorch);
    assert_eq!(detect_bytes("model.pth", &pytorch), FileKind::PyTorch);
    assert_eq!(detect_bytes("model.ckpt", &pytorch), FileKind::PyTorch);
    assert_eq!(detect_bytes("checkpoint", &pytorch), FileKind::PyTorch);
    assert_eq!(detect_bytes("unknown", &pytorch), FileKind::PyTorch);

    let plain_zip = fake_zip("readme.txt");
    assert_eq!(detect_bytes("unknown", &plain_zip), FileKind::Zip);
    assert_eq!(detect_bytes("model.pt", &plain_zip), FileKind::PyTorch);
    assert_eq!(detect_bytes("model.pth", &plain_zip), FileKind::PyTorch);
    assert_eq!(detect_bytes("model.ckpt", &plain_zip), FileKind::PyTorch);
    assert_eq!(detect_bytes("archive.zip", &plain_zip), FileKind::Zip);
    assert_eq!(
        detect_bytes("model.pt", b"non-zip payload"),
        FileKind::PyTorch
    );

    let tflite_header = b"\x10\x00\x00\x00TFL3rest";
    assert_eq!(detect_bytes("unknown", tflite_header), FileKind::Tflite);
    assert_eq!(
        detect_bytes("model.tflite", tflite_header),
        FileKind::Tflite
    );
    assert_eq!(
        detect_bytes("model.tflite", b"not a flatbuffer"),
        FileKind::Tflite
    );
    // TFLite is binary FlatBuffers, never ZIP, even with a ZIP-like payload.
    assert_eq!(
        detect_bytes("model.tflite", b"PK\x03\x04archive/data.pkl"),
        FileKind::Tflite
    );

    for name in ["schema.fbs", "model.fb", "model.flatbuffer"] {
        assert_eq!(
            detect_bytes(name, b"table T { a: int; }"),
            FileKind::FlatBuffers
        );
    }
    assert_eq!(
        detect_bytes("unknown", b"\x10\x00\x00\x00TFL3rest"),
        FileKind::Tflite
    );
}

#[test]
fn detects_glb_extension_and_magic() {
    let header = b"glTF\x02\x00\x00\x00\x0c\x00\x00\x00";
    assert_eq!(detect_bytes("model.glb", header), FileKind::Glb);
    assert_eq!(detect_bytes("MODEL.GLB", header), FileKind::Glb);
    assert_eq!(detect_bytes("unknown", header), FileKind::Glb);
    assert_eq!(detect_bytes("unknown", b"glTF"), FileKind::Glb);
    // The extension stays authoritative even for malformed/truncated files.
    assert_eq!(detect_bytes("model.glb", b"not a glb"), FileKind::Glb);
    assert_eq!(detect_bytes("model.glb", b"PK\x03\x04zip"), FileKind::Glb);
}

#[test]
fn detects_extensionless_gbk_text_and_rejects_binary_lookalikes() {
    let chinese = "这是用来检测中文编码的文本，包含足够多的汉字以便识别。\r\n第二行内容。\r\n";
    let (gbk, _, had_errors) = encoding_rs::GBK.encode(chinese);
    assert!(!had_errors);
    assert_eq!(detect_bytes("README", &gbk), FileKind::Text);
    assert_eq!(detect_bytes("notes.unknown", &gbk), FileKind::Text);
    assert!(looks_like_text(&gbk));
    let (short_gbk, _, _) = encoding_rs::GBK.encode("中文测试\n");
    assert_eq!(detect_bytes("README", &short_gbk), FileKind::Text);
    let (ambiguous_gbk, _, _) = encoding_rs::GBK.encode("你好");
    assert_eq!(detect_bytes("README", &ambiguous_gbk), FileKind::Text);

    // Empty, control-heavy, NUL-containing and random data stay binary when
    // there is no extension or a known binary extension.
    assert_eq!(detect_bytes("unknown", b""), FileKind::Binary);
    assert!(!looks_like_text(b""));
    assert_eq!(detect_bytes("blob", &[1, 2, 3, 4]), FileKind::Binary);
    assert_eq!(detect_bytes("blob", &[0xff; 64]), FileKind::Binary);
    assert_eq!(
        detect_bytes("blob", &[0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87]),
        FileKind::Binary
    );
    assert_eq!(detect_bytes("blob", b"hello\0world"), FileKind::Binary);
    // A GBK lead byte followed by an invalid trail byte must not sniff as text.
    assert_eq!(
        detect_bytes("blob", &[0xc4, 0x20, 0xff, 0xff]),
        FileKind::Binary
    );

    let mut state: u64 = 0x1234_5678_9abc_def0;
    let mut random = Vec::with_capacity(512);
    for _ in 0..512 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        random.push((state >> 24) as u8);
    }
    assert_eq!(detect_bytes("unknown", &random), FileKind::Binary);
}

#[test]
fn bomless_utf16_unknown_extensions_contain_nul_bytes_but_are_text() {
    let mut le = Vec::new();
    let mut be = Vec::new();
    for unit in "C:\\Users\\test\\notes.txt\r\nsecond line\r\n".encode_utf16() {
        le.extend_from_slice(&unit.to_le_bytes());
        be.extend_from_slice(&unit.to_be_bytes());
    }
    assert!(le.contains(&0));
    assert!(be.contains(&0));
    assert_eq!(detect_bytes("README", &le), FileKind::Text);
    assert_eq!(detect_bytes("notes.unknown", &le), FileKind::Text);
    assert_eq!(detect_bytes("README", &be), FileKind::Text);
    assert_eq!(detect_bytes("notes.unknown", &be), FileKind::Text);

    // Declared UTF-16 with invalid surrogates or disallowed controls is
    // rejected conservatively instead of accepting every BOM-prefixed blob.
    assert_eq!(
        detect_bytes("unknown", &[0xFF, 0xFE, 0x00, 0xD8, 0x41, 0x00]),
        FileKind::Binary
    );
    assert_eq!(
        detect_bytes("unknown", &[0xFE, 0xFF, 0x00, 0x01, 0x00, 0x41]),
        FileKind::Binary
    );
}

#[test]
fn ssh_detection_requires_known_wire_key_validation() {
    const BLOB: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
    use base64::Engine as _;

    // Comment lines before an option-prefixed authorized_keys line are
    // accepted, including when the file has no extension.
    let commented =
        format!("# managed keys\n\nenvironment=\"A=B\",no-pty ssh-ed25519 {BLOB} user@host\n");
    assert_eq!(
        detect_bytes("authorized_keys", commented.as_bytes()),
        FileKind::SshPublicKey
    );
    assert_eq!(
        detect_bytes(
            "README",
            format!("restrict ssh-ed25519 {BLOB}\n").as_bytes()
        ),
        FileKind::SshPublicKey
    );
    assert_eq!(
        detect_bytes(
            "README",
            format!("\u{FEFF}ssh-ed25519 {BLOB} user@host\r\n").as_bytes()
        ),
        FileKind::SshPublicKey
    );

    // Structurally plausible tokens whose wire blob is malformed or has an
    // unknown key type must stay text.
    let bad_blob = base64::engine::general_purpose::STANDARD
        .encode(b"\x00\x00\x00\x0bssh-ed25519\x00\x00\x00\x01x");
    assert_eq!(
        detect_bytes(
            "authorized_keys",
            format!("no-pty ssh-ed25519 {bad_blob} user@host\n").as_bytes()
        ),
        FileKind::Text
    );
    let fake_blob = base64::engine::general_purpose::STANDARD
        .encode(b"\x00\x00\x00\x08ssh-fake\x00\x00\x00\x04abcd");
    assert_eq!(
        detect_bytes(
            "authorized_keys",
            format!("ssh-fake {fake_blob} comment\n").as_bytes()
        ),
        FileKind::Text
    );
    assert_eq!(
        detect_bytes(
            "authorized_keys",
            format!("no-pty ssh-fake {fake_blob} comment\n").as_bytes()
        ),
        FileKind::Text
    );
    let trailing_blob = format!("{BLOB}AAAA");
    assert_eq!(
        detect_bytes(
            "authorized_keys",
            format!("no-pty ssh-ed25519 {trailing_blob} user@host\n").as_bytes()
        ),
        FileKind::Text
    );
}
