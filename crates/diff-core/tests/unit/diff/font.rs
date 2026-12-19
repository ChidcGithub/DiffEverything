//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use serde_json::json;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

fn read_fixture(relative: &str) -> Vec<u8> {
    std::fs::read(fixture(relative)).unwrap()
}

#[test]
fn extracts_font_metadata_and_advances() {
    let bytes = read_fixture("font/regular.ttf");
    let value = parse_font(&bytes).unwrap();
    assert_eq!(value["family"], "Lato");
    assert_eq!(value["subfamily"], "Regular");
    assert_eq!(value["weight"], 400);
    assert_eq!(value["bold"], false);
    assert!(value["number_of_glyphs"].as_u64().unwrap() > 100);
    assert_eq!(value["ascii_advances"].as_array().unwrap().len(), 95);
}

#[test]
fn extracts_woff_metadata() {
    let bytes = read_fixture("font/regular.woff");
    let value = parse_font(&bytes).unwrap();
    assert_eq!(value["family"], "Lato");
    assert_eq!(value["subfamily"], "Regular");
    assert_eq!(value["weight"], 400);
    assert!(value["number_of_glyphs"].as_u64().unwrap() > 100);
}

#[test]
fn extracts_woff2_metadata() {
    let bytes = read_fixture("font/regular.woff2");
    let value = parse_font(&bytes).unwrap();
    assert_eq!(value["family"], "Lato");
    assert_eq!(value["subfamily"], "Regular");
    assert_eq!(value["weight"], 400);
    assert!(value["number_of_glyphs"].as_u64().unwrap() > 100);
}

#[test]
fn rejects_non_font_bytes() {
    assert!(parse_font(b"not a font").is_err());
}

#[test]
fn extracts_rich_metadata_and_layout_features() {
    let value = parse_font(&read_fixture("font/regular.ttf")).unwrap();
    assert_eq!(value["full_name"], "Lato Regular");
    assert_eq!(value["post_script_name"], "Lato-Regular");
    assert_eq!(value["units_per_em"], 2000);
    assert_eq!(value["ascender"], 1974);
    assert_eq!(value["descender"], -426);
    assert_eq!(value["line_gap"], 0);
    assert_eq!(value["italic_angle"], 0.0);
    assert_eq!(value["os2_version"], 4);
    assert_eq!(value["vendor_id"], "tyPL");
    assert_eq!(value["fs_selection"], 192);
    assert_eq!(value["regular"], true);
    assert_eq!(value["oblique"], false);
    assert_eq!(value["typographic_metrics"], true);
    assert_eq!(value["embedding"], "installable");
    assert_eq!(value["subsetting_allowed"], true);
    assert_eq!(value["outline_embedding_allowed"], true);
    assert_eq!(value["typographic_ascender"], 1974);
    assert_eq!(value["typographic_descender"], -426);
    assert_eq!(value["typographic_line_gap"], 0);
    assert_eq!(value["windows_ascender"], 2233);
    assert_eq!(value["windows_descender"], -599);
    assert_eq!(value["x_height"], 1013);
    assert_eq!(value["capital_height"], 1433);
    assert_eq!(value["underline_position"], -466);
    assert_eq!(value["underline_thickness"], 89);
    assert_eq!(value["strikeout_position"], 550);
    assert_eq!(value["strikeout_thickness"], 89);
    assert_eq!(
        value["global_bounding_box"],
        json!([-1093, -537, 2685, 2157])
    );
    assert_eq!(value["unique_id"], "2.015;tyPL;Lato-Regular");
    assert_eq!(value["manufacturer"], "tyPoland Lukasz Dziedzic");
    assert_eq!(
        value["designer"],
        "Lukasz Dziedzic with Adam Twardoch and Botio Nikoltchev"
    );
    assert_eq!(value["vendor_url"], "http://www.typoland.com/");
    assert_eq!(value["designer_url"], "http://www.latofonts.com/");
    assert_eq!(value["license_url"], "http://scripts.sil.org/OFL");
    assert!(
        value["license"]
            .as_str()
            .unwrap()
            .contains("SIL Open Font License")
    );
    assert!(value["copyright"].as_str().unwrap().contains("tyPoland"));
    assert_eq!(value["typographic_family"], "");
    assert_eq!(value["typographic_subfamily"], "");
    assert_eq!(value["variable"], false);
    assert_eq!(value["variation_axes"], json!([]));
    assert_eq!(
        value["gsub_features"],
        json!([
            "calt", "case", "dlig", "dnom", "frac", "liga", "lnum", "numr", "onum", "ordn", "pnum",
            "salt", "sinf", "ss01", "ss02", "ss03", "ss04", "subs", "sups", "tnum"
        ])
    );
    assert_eq!(
        value["gsub_scripts"],
        json!(["DFLT", "cyrl", "grek", "latn"])
    );
    assert_eq!(value["gpos_features"], json!(["kern", "mark"]));
    assert_eq!(
        value["gpos_scripts"],
        json!(["DFLT", "cyrl", "grek", "latn"])
    );

    let bold = parse_font(&read_fixture("font/bold.ttf")).unwrap();
    assert_eq!(bold["weight"], 700);
    assert_eq!(bold["bold"], true);
    assert_eq!(bold["fs_selection"], 160);
    assert_eq!(bold["regular"], false);
    assert_eq!(bold["x_height"], 1026);
    assert_eq!(bold["capital_height"], 1446);
    assert_eq!(bold["underline_position"], -461);
    assert_eq!(bold["underline_thickness"], 99);
    assert_eq!(bold["width_metrics"]["unicode_advances"]["U+00E9"], 1068);
}

#[test]
fn extracts_unicode_coverage_and_advances() {
    let value = parse_font(&read_fixture("font/regular.ttf")).unwrap();
    let width = &value["width_metrics"];
    assert_eq!(width["unicode_codepoint_count"], 2164);
    let coverage = width["unicode_coverage"].as_array().unwrap();
    assert_eq!(coverage[0], json!([0, 0]));
    assert_eq!(coverage[1], json!([32, 126]));
    assert!(coverage.contains(&json!([160, 879])));
    let covers = |codepoint: u32| {
        coverage.iter().any(|range| {
            let start = range[0].as_u64().unwrap() as u32;
            let end = range[1].as_u64().unwrap() as u32;
            (start..=end).contains(&codepoint)
        })
    };
    assert!(covers(0x20AC));
    assert!(covers(0x0410));
    assert!(covers(0x03B1));
    assert!(!covers(0x1F600));

    let advances = width["unicode_advances"].as_object().unwrap();
    assert_eq!(advances.len(), 2164);
    assert_eq!(
        advances.get("U+0041").unwrap(),
        &value["ascii_advances"][33]
    );
    assert_eq!(advances.get("U+00E9").unwrap(), &json!(1056));
    assert_eq!(advances.get("U+20AC").unwrap(), &json!(1160));
    assert_eq!(advances.get("U+2014").unwrap(), &json!(1587));
    assert_eq!(advances.get("U+0410").unwrap(), &json!(1350));
    assert_eq!(advances.get("U+03B1").unwrap(), &json!(1184));
}

#[test]
fn all_wrappers_parse_identically() {
    for stem in ["regular", "bold"] {
        let ttf = parse_font(&read_fixture(&format!("font/{stem}.ttf"))).unwrap();
        let woff = parse_font(&read_fixture(&format!("font/{stem}.woff"))).unwrap();
        let woff2 = parse_font(&read_fixture(&format!("font/{stem}.woff2"))).unwrap();
        assert_eq!(ttf, woff, "{stem}.woff differs from {stem}.ttf");
        assert_eq!(ttf, woff2, "{stem}.woff2 differs from {stem}.ttf");
    }
}

#[test]
fn parses_bmp_and_non_bmp_cmap_format_12() {
    let data = minimal_format12_font();
    let value = parse_font(&data).unwrap();
    assert_eq!(value["family"], "");
    assert_eq!(value["subfamily"], "");
    assert_eq!(value["units_per_em"], 1000);
    assert_eq!(value["number_of_glyphs"], 3);
    assert_eq!(value["weight"], 400);
    assert_eq!(value["bold"], false);
    assert_eq!(value["vendor_id"], Value::Null);
    assert_eq!(value["embedding"], Value::Null);
    assert_eq!(value["x_height"], Value::Null);
    assert_eq!(value["underline_position"], Value::Null);
    assert_eq!(value["gsub_features"], json!([]));
    assert_eq!(value["gpos_scripts"], json!([]));
    assert_eq!(value["global_bounding_box"], json!([-100, -200, 1100, 900]));

    let width = &value["width_metrics"];
    assert_eq!(width["unicode_codepoint_count"], 2);
    assert_eq!(
        width["unicode_coverage"],
        json!([[65, 65], [128512, 128512]])
    );
    assert_eq!(width["unicode_advances"]["U+0041"], 600);
    assert_eq!(width["unicode_advances"]["U+1F600"], 1000);
    assert_eq!(value["ascii_advances"][33], 600);
    assert_eq!(value["ascii_advances"][34], 0);
}

#[test]
fn parses_all_faces_of_font_collection() {
    let regular = read_fixture("font/regular.ttf");
    let bold = read_fixture("font/bold.ttf");
    let ttc = build_ttc(&[&regular, &bold]);
    let value = parse_font(&ttc).unwrap();
    assert_eq!(value["family"], "Lato");
    assert_eq!(value["subfamily"], "Regular");
    assert_eq!(value["weight"], 400);
    let faces = value["faces"].as_array().unwrap();
    assert_eq!(faces.len(), 2);
    assert_eq!(faces[0]["subfamily"], "Regular");
    assert_eq!(faces[0]["weight"], 400);
    assert_eq!(faces[1]["subfamily"], "Bold");
    assert_eq!(faces[1]["weight"], 700);
    assert_eq!(faces[1]["regular"], false);
    assert_eq!(
        faces[1]["width_metrics"]["unicode_advances"]["U+00E9"],
        1068
    );

    let single = build_ttc(&[&regular]);
    let single_value = parse_font(&single).unwrap();
    assert!(single_value.get("faces").is_none());
    assert_eq!(single_value, parse_font(&regular).unwrap());
}

#[test]
fn rejects_corrupted_and_truncated_font_wrappers() {
    let ttf = read_fixture("font/regular.ttf");
    for length in [0, 4, 12, 100, 300] {
        assert!(
            parse_font(&ttf[..length]).is_err(),
            "truncated TTF at {length} bytes should fail"
        );
    }

    let woff = read_fixture("font/regular.woff");
    assert!(parse_font(&woff[..20]).is_err());
    let mut bad = woff.clone();
    bad[8..12].copy_from_slice(&((woff.len() as u32) + 1).to_be_bytes());
    let error = parse_font(&bad).unwrap_err();
    assert!(error.contains("truncated WOFF"), "{error}");
    let mut bad = woff.clone();
    bad[14..16].copy_from_slice(&1u16.to_be_bytes());
    let error = parse_font(&bad).unwrap_err();
    assert!(error.contains("reserved"), "{error}");
    let table_count = u16::from_be_bytes([woff[12], woff[13]]) as usize;
    let mut bad = woff.clone();
    let first_tag: [u8; 4] = woff[44..48].try_into().unwrap();
    bad[44 + 20..44 + 24].copy_from_slice(&first_tag);
    let error = parse_font(&bad).unwrap_err();
    assert!(error.contains("duplicate"), "{error}");
    let mut bad = woff.clone();
    let mut compressed_index = None;
    for index in 0..table_count {
        let base = 44 + index * 20;
        let compressed = u32::from_be_bytes(woff[base + 8..base + 12].try_into().unwrap()) as usize;
        let original = u32::from_be_bytes(woff[base + 12..base + 16].try_into().unwrap()) as usize;
        if compressed > 0 && compressed < original {
            let offset = u32::from_be_bytes(woff[base + 4..base + 8].try_into().unwrap()) as usize;
            bad[offset] ^= 0xFF;
            compressed_index = Some(index);
            break;
        }
    }
    assert!(compressed_index.is_some());
    assert!(parse_font(&bad).is_err());

    let woff2 = read_fixture("font/regular.woff2");
    assert!(parse_font(&woff2[..40]).is_err());
    let mut bad = woff2.clone();
    bad[8..12].copy_from_slice(&((woff2.len() as u32) + 1).to_be_bytes());
    let error = parse_font(&bad).unwrap_err();
    assert!(error.contains("truncated WOFF2"), "{error}");
    let mut bad = woff2.clone();
    bad[14..16].copy_from_slice(&1u16.to_be_bytes());
    let error = parse_font(&bad).unwrap_err();
    assert!(error.contains("reserved"), "{error}");
    let mut bad = woff2.clone();
    bad[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
    let error = parse_font(&bad).unwrap_err();
    assert!(error.contains("uncompressed size"), "{error}");
    let mut bad = woff2.clone();
    bad[12..14].copy_from_slice(&u16::MAX.to_be_bytes());
    let error = parse_font(&bad).unwrap_err();
    assert!(error.contains("table directory"), "{error}");
}

fn build_sfnt(tables: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut entries: Vec<(&[u8; 4], Vec<u8>)> = tables
        .iter()
        .map(|(tag, data)| (*tag, data.clone()))
        .collect();
    entries.sort_by_key(|(tag, _)| **tag);
    let table_count = entries.len();
    let mut search_range = 1usize;
    let mut entry_selector = 0u16;
    while search_range * 2 <= table_count {
        search_range *= 2;
        entry_selector += 1;
    }
    search_range *= 16;
    let mut offset = 12 + table_count * 16;
    let mut offsets = Vec::with_capacity(table_count);
    for (_, data) in &entries {
        offsets.push(offset as u32);
        offset += (data.len() + 3) & !3;
    }
    let mut out = Vec::with_capacity(offset);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(table_count as u16).to_be_bytes());
    out.extend_from_slice(&(search_range as u16).to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&((table_count * 16 - search_range) as u16).to_be_bytes());
    for (index, (tag, data)) in entries.iter().enumerate() {
        out.extend_from_slice(*tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&offsets[index].to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    }
    for (_, data) in &entries {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn minimal_format12_font() -> Vec<u8> {
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[36..38].copy_from_slice(&(-100i16).to_be_bytes());
    head[38..40].copy_from_slice(&(-200i16).to_be_bytes());
    head[40..42].copy_from_slice(&1100i16.to_be_bytes());
    head[42..44].copy_from_slice(&900i16.to_be_bytes());

    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[8..10].copy_from_slice(&100i16.to_be_bytes());
    hhea[34..36].copy_from_slice(&3u16.to_be_bytes());

    let mut maxp = Vec::new();
    maxp.extend_from_slice(&0x0000_5000u32.to_be_bytes());
    maxp.extend_from_slice(&3u16.to_be_bytes());

    let mut hmtx = Vec::new();
    for advance in [500u16, 600, 1000] {
        hmtx.extend_from_slice(&advance.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
    }

    let mut cmap = Vec::new();
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&3u16.to_be_bytes());
    cmap.extend_from_slice(&10u16.to_be_bytes());
    cmap.extend_from_slice(&12u32.to_be_bytes());
    let groups = [(0x41u32, 0x41u32, 1u32), (0x1F600, 0x1F600, 2)];
    cmap.extend_from_slice(&12u16.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&((16 + groups.len() * 12) as u32).to_be_bytes());
    cmap.extend_from_slice(&0u32.to_be_bytes());
    cmap.extend_from_slice(&(groups.len() as u32).to_be_bytes());
    for (start, end, glyph) in groups {
        cmap.extend_from_slice(&start.to_be_bytes());
        cmap.extend_from_slice(&end.to_be_bytes());
        cmap.extend_from_slice(&glyph.to_be_bytes());
    }

    build_sfnt(&[
        (b"cmap", cmap),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"maxp", maxp),
    ])
}

fn build_ttc(fonts: &[&[u8]]) -> Vec<u8> {
    struct SourceTable<'a> {
        tag: [u8; 4],
        checksum: [u8; 4],
        data: &'a [u8],
    }

    let mut parsed = Vec::new();
    for font in fonts {
        let count = u16::from_be_bytes([font[4], font[5]]) as usize;
        let mut tables = Vec::with_capacity(count);
        for index in 0..count {
            let base = 12 + index * 16;
            let tag: [u8; 4] = font[base..base + 4].try_into().unwrap();
            let checksum: [u8; 4] = font[base + 4..base + 8].try_into().unwrap();
            let offset = u32::from_be_bytes(font[base + 8..base + 12].try_into().unwrap()) as usize;
            let length =
                u32::from_be_bytes(font[base + 12..base + 16].try_into().unwrap()) as usize;
            tables.push(SourceTable {
                tag,
                checksum,
                data: &font[offset..offset + length],
            });
        }
        parsed.push((&font[0..4], &font[6..12], tables));
    }

    let mut face_offsets = Vec::new();
    let mut cursor = 12 + 4 * fonts.len();
    for (_, _, tables) in &parsed {
        face_offsets.push(cursor);
        cursor += 12 + 16 * tables.len();
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(fonts.len() as u32).to_be_bytes());
    for offset in &face_offsets {
        out.extend_from_slice(&(*offset as u32).to_be_bytes());
    }

    let mut patch_offsets = Vec::new();
    for (font_index, (flavor, header_rest, tables)) in parsed.iter().enumerate() {
        assert_eq!(out.len(), face_offsets[font_index]);
        out.extend_from_slice(flavor);
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(header_rest);
        let mut positions = Vec::new();
        for table in tables {
            out.extend_from_slice(&table.tag);
            out.extend_from_slice(&table.checksum);
            positions.push(out.len());
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(table.data.len() as u32).to_be_bytes());
        }
        patch_offsets.push(positions);
    }
    for (font_index, (_, _, tables)) in parsed.iter().enumerate() {
        for (table_index, table) in tables.iter().enumerate() {
            while out.len() % 4 != 0 {
                out.push(0);
            }
            let offset = out.len() as u32;
            let position = patch_offsets[font_index][table_index];
            out[position..position + 4].copy_from_slice(&offset.to_be_bytes());
            out.extend_from_slice(table.data);
        }
    }
    out
}
