//! Bounded, panic-safe 32-bit PowerPC/PowerPC64 instruction decoder for
//! embedded disassembly.
//!
//! Covers common integer arithmetic/logical/rotate/multiply/divide, loads and
//! stores, compare, branch/branch-register and CR/system basics. Unknown
//! encodings return `Unknown` so the caller emits raw `.word` data.

use super::DecodeStep;

fn sign_extend(value: u32, bits: u32) -> i64 {
    let bits = bits.clamp(1, 32);
    let mask = if bits == 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << bits) - 1
    };
    let value = u64::from(value) & mask;
    let shift = 64 - bits;
    ((value << shift) as i64) >> shift
}

fn read_word(bytes: &[u8], little_endian: bool) -> Option<u32> {
    let value: [u8; 4] = bytes.get(0..4)?.try_into().ok()?;
    Some(if little_endian {
        u32::from_le_bytes(value)
    } else {
        u32::from_be_bytes(value)
    })
}

fn cr(bf: u32) -> String {
    format!("cr{}", bf & 0x7)
}

fn format_compare(name: &str, bf: u32, left: &str, right: &str) -> String {
    if bf == 0 {
        format!("{name} {left}, {right}")
    } else {
        format!("{name} cr{bf}, {left}, {right}")
    }
}

fn rc_suffix(rc: bool) -> &'static str {
    if rc { "." } else { "" }
}

pub(super) fn decode(bytes: &[u8], address: u64, is_64: bool, little_endian: bool) -> DecodeStep {
    let Some(word) = read_word(bytes, little_endian) else {
        return DecodeStep::Truncated;
    };
    match decode_word(word, address, is_64) {
        Some(text) => DecodeStep::Instruction { len: 4, text },
        None => DecodeStep::Unknown { len: 4 },
    }
}

fn decode_word(word: u32, address: u64, is_64: bool) -> Option<String> {
    let opcode = word >> 26;
    match opcode {
        3 => decode_twi(word),
        7 => decode_addi_form(word, "mulli"),
        8 => decode_addi_form(word, "subfic"),
        10 => decode_compare_immediate(word, false, is_64),
        11 => decode_compare_immediate(word, true, is_64),
        12 => decode_addi_form(word, "addic"),
        13 => decode_addi_form(word, "addic."),
        14 => decode_addi_form(word, "addi"),
        15 => decode_addi_form(word, "addis"),
        16 => decode_bc(word, address),
        17 => {
            if word & 0x03ff_ffff == 2 {
                Some("sc".to_string())
            } else {
                None
            }
        }
        18 => decode_b(word, address),
        19 => decode_xl(word),
        20 => decode_rotate(word, "rlwimi"),
        21 => decode_rotate(word, "rlwinm"),
        23 => decode_rlwnm(word),
        24..=29 => decode_logical_immediate(word, opcode),
        30 if is_64 => decode_md_rotate(word),
        31 => decode_x_form(word, is_64),
        32..=47 => decode_d_form(word, opcode),
        48..=55 => decode_float_d_form(word, opcode),
        58 | 62 if is_64 => decode_ds_form(word, opcode),
        59 => decode_fp_a_form(word, true),
        63 => decode_fp_a_form(word, false),
        _ => None,
    }
}

fn decode_md_rotate(word: u32) -> Option<String> {
    let rs = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let rc = rc_suffix(word & 1 != 0);
    let high_xo = (word >> 2) & 0x7;
    let mask_field = (word >> 5) & 0x3f;
    let mask = ((mask_field >> 1) & 0x1f) | ((mask_field & 1) << 5);
    if high_xo <= 3 {
        let name = match high_xo {
            0 => "rldicl",
            1 => "rldicr",
            2 => "rldic",
            _ => "rldimi",
        };
        let sh = ((word >> 11) & 0x1f) | (((word >> 1) & 1) << 5);
        return Some(format!("{name}{rc} r{ra}, r{rs}, {sh}, {mask}"));
    }
    if high_xo == 4 {
        let mds_xo = (word >> 1) & 0x1f;
        let rb = (word >> 11) & 0x1f;
        let name = match mds_xo {
            8 => "rldcl",
            9 => "rldcr",
            _ => return None,
        };
        return Some(format!("{name}{rc} r{ra}, r{rs}, r{rb}, {mask}"));
    }
    None
}

fn decode_float_d_form(word: u32, opcode: u32) -> Option<String> {
    // Update forms (49/51/53/55) are left undecoded so arbitrary data words
    // such as 0xdeadbeef fall back to raw .word output.
    let name = match opcode {
        48 => "lfs",
        50 => "lfd",
        52 => "stfs",
        54 => "stfd",
        _ => return None,
    };
    let frt = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let disp = sign_extend(word & 0xffff, 16);
    Some(format!("{name} f{frt}, {disp}(r{ra})"))
}

fn decode_fp_a_form(word: u32, single: bool) -> Option<String> {
    let xo = (word >> 1) & 0x1f;
    let frd = (word >> 21) & 0x1f;
    let fra = (word >> 16) & 0x1f;
    let frb = (word >> 11) & 0x1f;
    let frc = (word >> 6) & 0x1f;
    let suffix = if single { "s" } else { "" };
    let rc = rc_suffix(word & 1 != 0);
    let base = match xo {
        18 => format!("fdiv{suffix}"),
        20 => format!("fsub{suffix}"),
        21 => format!("fadd{suffix}"),
        22 => format!("fsqrt{suffix}"),
        23 => "fsel".to_string(),
        24 if single => "fres".to_string(),
        25 => format!("fmul{suffix}"),
        26 => format!("frsqrte{suffix}"),
        28 => format!("fmsub{suffix}"),
        29 => format!("fmadd{suffix}"),
        30 => format!("fnmsub{suffix}"),
        31 => format!("fnmadd{suffix}"),
        _ => return None,
    };
    let operands = match xo {
        22 | 24 | 26 => format!("f{frd}, f{frb}"),
        25 => format!("f{frd}, f{fra}, f{frc}"),
        23 | 28 | 29 | 30 | 31 => format!("f{frd}, f{fra}, f{frc}, f{frb}"),
        _ => format!("f{frd}, f{fra}, f{frb}"),
    };
    Some(format!("{base}{rc} {operands}"))
}

fn decode_addi_form(word: u32, name: &str) -> Option<String> {
    let rt = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let imm = sign_extend(word & 0xffff, 16);
    Some(format!("{name} r{rt}, r{ra}, {imm}"))
}

fn decode_logical_immediate(word: u32, opcode: u32) -> Option<String> {
    let rs = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let uimm = word & 0xffff;
    if opcode == 24 && rs == 0 && ra == 0 && uimm == 0 {
        return Some("nop".to_string());
    }
    let name = match opcode {
        24 => "ori",
        25 => "oris",
        26 => "xori",
        27 => "xoris",
        28 => "andi.",
        29 => "andis.",
        _ => return None,
    };
    Some(format!("{name} r{ra}, r{rs}, 0x{uimm:x}"))
}

fn decode_compare_immediate(word: u32, signed: bool, is_64: bool) -> Option<String> {
    let bf = (word >> 23) & 0x7;
    let l = (word >> 21) & 1;
    if l != 0 && !is_64 {
        return None;
    }
    let name = match (signed, l) {
        (true, 0) => "cmpwi",
        (true, _) => "cmpdi",
        (false, 0) => "cmplwi",
        (false, _) => "cmpldi",
    };
    let ra = format!("r{}", (word >> 16) & 0x1f);
    let imm = if signed {
        sign_extend(word & 0xffff, 16).to_string()
    } else {
        format!("0x{:x}", word & 0xffff)
    };
    Some(format_compare(name, bf, &ra, &imm))
}

fn decode_compare_x(word: u32, xo: u32, is_64: bool) -> Option<String> {
    let bf = (word >> 23) & 0x7;
    let l = (word >> 21) & 1;
    if l != 0 && !is_64 {
        return None;
    }
    let name = match (xo, l) {
        (0, 0) => "cmpw",
        (0, _) => "cmpd",
        (32, 0) => "cmplw",
        (32, _) => "cmpld",
        _ => return None,
    };
    let ra = format!("r{}", (word >> 16) & 0x1f);
    let rb = format!("r{}", (word >> 11) & 0x1f);
    Some(format_compare(name, bf, &ra, &rb))
}

fn decode_bc(word: u32, address: u64) -> Option<String> {
    let bo = (word >> 21) & 0x1f;
    let bi = (word >> 16) & 0x1f;
    let aa = word & 2 != 0;
    let lk = word & 1 != 0;
    let offset = sign_extend((word >> 2) & 0x3fff, 14) << 2;
    let target = if aa {
        offset as u64
    } else {
        address.wrapping_add(offset as u64)
    };
    let name = match (aa, lk) {
        (false, false) => "bc",
        (true, false) => "bca",
        (false, true) => "bcl",
        (true, true) => "bcla",
    };
    Some(format!("{name} {bo}, {bi}, 0x{target:x}"))
}

fn decode_b(word: u32, address: u64) -> Option<String> {
    let aa = word & 2 != 0;
    let lk = word & 1 != 0;
    let offset = sign_extend((word >> 2) & 0xff_ffff, 24) << 2;
    let target = if aa {
        offset as u64
    } else {
        address.wrapping_add(offset as u64)
    };
    let name = match (aa, lk) {
        (false, false) => "b",
        (true, false) => "ba",
        (false, true) => "bl",
        (true, true) => "bla",
    };
    Some(format!("{name} 0x{target:x}"))
}

fn decode_xl(word: u32) -> Option<String> {
    let xo = (word >> 1) & 0x3ff;
    match xo {
        0 => {
            let bf = (word >> 23) & 0x7;
            let bfa = (word >> 18) & 0x7;
            Some(format!("mcrf {}, {}", cr(bf), cr(bfa)))
        }
        16 => decode_branch_register(word, false),
        33 => decode_cr_logical(word, "crnor"),
        50 => Some("rfi".to_string()),
        129 => decode_cr_logical(word, "crandc"),
        150 => Some("isync".to_string()),
        193 => decode_cr_logical(word, "crxor"),
        225 => decode_cr_logical(word, "crnand"),
        257 => decode_cr_logical(word, "crand"),
        289 => decode_cr_logical(word, "creqv"),
        417 => decode_cr_logical(word, "crorc"),
        449 => decode_cr_logical(word, "cror"),
        528 => decode_branch_register(word, true),
        _ => None,
    }
}

fn decode_cr_logical(word: u32, name: &str) -> Option<String> {
    let bt = (word >> 21) & 0x1f;
    let ba = (word >> 16) & 0x1f;
    let bb = (word >> 11) & 0x1f;
    Some(format!("{name} {bt}, {ba}, {bb}"))
}

fn decode_branch_register(word: u32, to_ctr: bool) -> Option<String> {
    let bo = (word >> 21) & 0x1f;
    let bi = (word >> 16) & 0x1f;
    let bh = (word >> 13) & 0x7;
    let lk = word & 1 != 0;
    if bo == 20 && bi == 0 && bh == 0 {
        let name = match (to_ctr, lk) {
            (false, false) => "blr",
            (false, true) => "blrl",
            (true, false) => "bctr",
            (true, true) => "bctrl",
        };
        return Some(name.to_string());
    }
    let name = match (to_ctr, lk) {
        (false, false) => "bclr",
        (false, true) => "bclrl",
        (true, false) => "bcctr",
        (true, true) => "bcctrl",
    };
    if bh == 0 {
        Some(format!("{name} {bo}, {bi}"))
    } else {
        Some(format!("{name} {bo}, {bi}, {bh}"))
    }
}

fn decode_rotate(word: u32, name: &str) -> Option<String> {
    let rs = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let sh = (word >> 11) & 0x1f;
    let mb = (word >> 6) & 0x1f;
    let me = (word >> 1) & 0x1f;
    let suffix = rc_suffix(word & 1 != 0);
    Some(format!("{name}{suffix} r{ra}, r{rs}, {sh}, {mb}, {me}"))
}

fn decode_rlwnm(word: u32) -> Option<String> {
    let rs = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let rb = (word >> 11) & 0x1f;
    let mb = (word >> 6) & 0x1f;
    let me = (word >> 1) & 0x1f;
    let suffix = rc_suffix(word & 1 != 0);
    Some(format!("rlwnm{suffix} r{ra}, r{rs}, r{rb}, {mb}, {me}"))
}

fn decode_d_form(word: u32, opcode: u32) -> Option<String> {
    let name = match opcode {
        32 => "lwz",
        33 => "lwzu",
        34 => "lbz",
        35 => "lbzu",
        36 => "stw",
        37 => "stwu",
        38 => "stb",
        39 => "stbu",
        40 => "lhz",
        41 => "lhzu",
        42 => "lha",
        43 => "lhau",
        44 => "sth",
        45 => "sthu",
        46 => "lmw",
        47 => "stmw",
        _ => return None,
    };
    let rt = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let disp = sign_extend(word & 0xffff, 16);
    Some(format!("{name} r{rt}, {disp}(r{ra})"))
}

fn decode_ds_form(word: u32, opcode: u32) -> Option<String> {
    let name = match (opcode, word & 3) {
        (58, 0) => "ld",
        (58, 1) => "ldu",
        (58, 2) => "lwa",
        (62, 0) => "std",
        (62, 1) => "stdu",
        _ => return None,
    };
    let rt = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let disp = sign_extend((word >> 2) & 0x3fff, 14) << 2;
    Some(format!("{name} r{rt}, {disp}(r{ra})"))
}

fn decode_twi(word: u32) -> Option<String> {
    let to = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let imm = sign_extend(word & 0xffff, 16);
    Some(format!("twi {to}, r{ra}, {imm}"))
}

fn decode_x_form(word: u32, is_64: bool) -> Option<String> {
    let xo = (word >> 1) & 0x3ff;
    if xo == 0 || xo == 32 {
        return decode_compare_x(word, xo, is_64);
    }
    if let Some(text) = decode_xo_arithmetic(word, xo, is_64) {
        return Some(text);
    }

    let rt = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let rb = (word >> 11) & 0x1f;
    let rc = word & 1 != 0;
    match xo {
        19 => Some(format!("mfcr r{rt}")),
        24 => Some(format!("slw{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        26 => Some(format!("cntlzw{} r{ra}, r{rt}", rc_suffix(rc))),
        27 if is_64 => Some(format!("sld{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        28 => Some(format!("and{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        58 if is_64 => Some(format!("cntlzd{} r{ra}, r{rt}", rc_suffix(rc))),
        60 => Some(format!("andc{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        124 => Some(format!("nor{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        144 => {
            let fxm = (word >> 12) & 0xff;
            Some(format!("mtcrf 0x{fxm:02x}, r{rt}"))
        }
        284 => Some(format!("eqv{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        316 => Some(format!("xor{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        339 | 467 => decode_spr_move(word, xo, rt),
        412 => Some(format!("orc{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        444 => {
            if rt == rb {
                Some(format!("mr{} r{ra}, r{rt}", rc_suffix(rc)))
            } else {
                Some(format!("or{} r{ra}, r{rt}, r{rb}", rc_suffix(rc)))
            }
        }
        476 => Some(format!("nand{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        536 => Some(format!("srw{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        539 if is_64 => Some(format!("srd{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        792 => Some(format!("sraw{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        794 if is_64 => Some(format!("srad{} r{ra}, r{rt}, r{rb}", rc_suffix(rc))),
        824 => {
            let sh = (word >> 11) & 0x1f;
            Some(format!("srawi{} r{ra}, r{rt}, {sh}", rc_suffix(rc)))
        }
        922 => Some(format!("extsh{} r{ra}, r{rt}", rc_suffix(rc))),
        954 => Some(format!("extsb{} r{ra}, r{rt}", rc_suffix(rc))),
        986 if is_64 => Some(format!("extsw{} r{ra}, r{rt}", rc_suffix(rc))),
        598 => Some("sync".to_string()),
        854 => Some("eieio".to_string()),
        4 => Some(format!("tw {rt}, r{ra}, r{rb}")),
        20 => Some(format!("lwarx r{rt}, r{ra}, r{rb}")),
        21 if is_64 => Some(format!("ldx r{rt}, r{ra}, r{rb}")),
        23 => Some(format!("lwzx r{rt}, r{ra}, r{rb}")),
        53 if is_64 => Some(format!("ldux r{rt}, r{ra}, r{rb}")),
        55 => Some(format!("lwzux r{rt}, r{ra}, r{rb}")),
        84 if is_64 => Some(format!("ldarx r{rt}, r{ra}, r{rb}")),
        87 => Some(format!("lbzx r{rt}, r{ra}, r{rb}")),
        119 => Some(format!("lbzux r{rt}, r{ra}, r{rb}")),
        149 if is_64 => Some(format!("stdx r{rt}, r{ra}, r{rb}")),
        150 => Some(format!("stwcx. r{rt}, r{ra}, r{rb}")),
        151 => Some(format!("stwx r{rt}, r{ra}, r{rb}")),
        181 if is_64 => Some(format!("stdux r{rt}, r{ra}, r{rb}")),
        183 => Some(format!("stwux r{rt}, r{ra}, r{rb}")),
        214 if is_64 => Some(format!("stdcx. r{rt}, r{ra}, r{rb}")),
        215 => Some(format!("stbx r{rt}, r{ra}, r{rb}")),
        247 => Some(format!("stbux r{rt}, r{ra}, r{rb}")),
        279 => Some(format!("lhzx r{rt}, r{ra}, r{rb}")),
        311 => Some(format!("lhzux r{rt}, r{ra}, r{rb}")),
        341 if is_64 => Some(format!("lwax r{rt}, r{ra}, r{rb}")),
        343 => Some(format!("lhax r{rt}, r{ra}, r{rb}")),
        373 if is_64 => Some(format!("lwaux r{rt}, r{ra}, r{rb}")),
        375 => Some(format!("lhaux r{rt}, r{ra}, r{rb}")),
        407 => Some(format!("sthx r{rt}, r{ra}, r{rb}")),
        439 => Some(format!("sthux r{rt}, r{ra}, r{rb}")),
        534 => Some(format!("lwbrx r{rt}, r{ra}, r{rb}")),
        535 => Some(format!("lfsx f{rt}, r{ra}, r{rb}")),
        567 => Some(format!("lfsux f{rt}, r{ra}, r{rb}")),
        599 => Some(format!("lfdx f{rt}, r{ra}, r{rb}")),
        631 => Some(format!("lfdux f{rt}, r{ra}, r{rb}")),
        662 => Some(format!("stwbrx r{rt}, r{ra}, r{rb}")),
        663 => Some(format!("stfsx f{rt}, r{ra}, r{rb}")),
        695 => Some(format!("stfsux f{rt}, r{ra}, r{rb}")),
        727 => Some(format!("stfdx f{rt}, r{ra}, r{rb}")),
        759 => Some(format!("stfdux f{rt}, r{ra}, r{rb}")),
        790 => Some(format!("lhbrx r{rt}, r{ra}, r{rb}")),
        918 => Some(format!("sthbrx r{rt}, r{ra}, r{rb}")),
        _ => None,
    }
}

fn decode_xo_arithmetic(word: u32, xo: u32, is_64: bool) -> Option<String> {
    let oe = xo & 0x200 != 0;
    let base_xo = xo & 0x1ff;
    let rt = (word >> 21) & 0x1f;
    let ra = (word >> 16) & 0x1f;
    let rb = (word >> 11) & 0x1f;
    let suffix = format!("{}{}", if oe { "o" } else { "" }, rc_suffix(word & 1 != 0));
    let (name, operands) = match base_xo {
        266 => ("add", 3),
        10 => ("addc", 3),
        138 => ("adde", 3),
        234 => ("addme", 2),
        202 => ("addze", 2),
        40 => ("subf", 3),
        8 => ("subfc", 3),
        136 => ("subfe", 3),
        232 => ("subfme", 2),
        200 => ("subfze", 2),
        104 => ("neg", 2),
        235 => ("mullw", 3),
        75 => ("mulhw", 3),
        11 => ("mulhwu", 3),
        233 if is_64 => ("mulld", 3),
        73 if is_64 => ("mulhd", 3),
        9 if is_64 => ("mulhdu", 3),
        491 => ("divw", 3),
        459 => ("divwu", 3),
        489 if is_64 => ("divd", 3),
        457 if is_64 => ("divdu", 3),
        _ => return None,
    };
    if operands == 3 {
        Some(format!("{name}{suffix} r{rt}, r{ra}, r{rb}"))
    } else {
        Some(format!("{name}{suffix} r{rt}, r{ra}"))
    }
}

fn spr_name(spr: u32) -> Option<&'static str> {
    match spr {
        1 => Some("xer"),
        8 => Some("lr"),
        9 => Some("ctr"),
        18 => Some("dsisr"),
        19 => Some("dar"),
        22 => Some("dec"),
        26 => Some("srr0"),
        27 => Some("srr1"),
        256 => Some("vrsave"),
        287 => Some("pvr"),
        _ => None,
    }
}

fn decode_spr_move(word: u32, xo: u32, rt: u32) -> Option<String> {
    let field = (word >> 11) & 0x3ff;
    let spr = ((field >> 5) & 0x1f) | ((field & 0x1f) << 5);
    let move_to = xo == 467;
    if let Some(name) = spr_name(spr) {
        let prefix = if move_to { "mt" } else { "mf" };
        return Some(format!("{prefix}{name} r{rt}"));
    }
    if move_to {
        Some(format!("mtspr {spr}, r{rt}"))
    } else {
        Some(format!("mfspr r{rt}, {spr}"))
    }
}
