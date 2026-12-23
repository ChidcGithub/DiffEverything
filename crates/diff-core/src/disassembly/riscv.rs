//! Bounded, panic-safe RISC-V (RV32I/RV64I base integer, M/A subsets and
//! common compressed RVC) instruction decoder for embedded disassembly.
//!
//! The decoder never indexes untrusted data directly and reports unknown
//! encodings or truncated input so the caller can fall back to raw
//! `.hword`/`.word` data. It intentionally covers the common base and
//! compressed instructions used by compiler output rather than the full ISA.

use super::DecodeStep;

const REG_NAMES: [&str; 32] = [
    "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4",
    "a5", "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "t3", "t4",
    "t5", "t6",
];

const FREG_NAMES: [&str; 32] = [
    "ft0", "ft1", "ft2", "ft3", "ft4", "ft5", "ft6", "ft7", "fs0", "fs1", "fa0", "fa1", "fa2",
    "fa3", "fa4", "fa5", "fa6", "fa7", "fs2", "fs3", "fs4", "fs5", "fs6", "fs7", "fs8", "fs9",
    "fs10", "fs11", "ft8", "ft9", "ft10", "ft11",
];

fn reg(index: u32) -> &'static str {
    REG_NAMES
        .get((index & 0x1f) as usize)
        .copied()
        .unwrap_or("zero")
}

fn freg(index: u32) -> &'static str {
    FREG_NAMES
        .get((index & 0x1f) as usize)
        .copied()
        .unwrap_or("ft0")
}

fn rounding_mode(funct3: u32) -> Option<&'static str> {
    match funct3 {
        0 => Some("rne"),
        1 => Some("rtz"),
        2 => Some("rdn"),
        3 => Some("rup"),
        4 => Some("rmm"),
        7 => Some("dyn"),
        _ => None,
    }
}

fn read_u16(bytes: &[u8], little_endian: bool) -> Option<u16> {
    let value: [u8; 2] = bytes.get(0..2)?.try_into().ok()?;
    Some(if little_endian {
        u16::from_le_bytes(value)
    } else {
        u16::from_be_bytes(value)
    })
}

fn read_u32(bytes: &[u8], little_endian: bool) -> Option<u32> {
    let value: [u8; 4] = bytes.get(0..4)?.try_into().ok()?;
    Some(if little_endian {
        u32::from_le_bytes(value)
    } else {
        u32::from_be_bytes(value)
    })
}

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

fn imm_i(word: u32) -> i64 {
    sign_extend((word >> 20) & 0xfff, 12)
}

fn imm_s(word: u32) -> i64 {
    let value = ((word >> 7) & 0x1f) | (((word >> 25) & 0x7f) << 5);
    sign_extend(value, 12)
}

fn imm_b(word: u32) -> i64 {
    let value = (((word >> 31) & 1) << 12)
        | (((word >> 7) & 1) << 11)
        | (((word >> 25) & 0x3f) << 5)
        | (((word >> 8) & 0xf) << 1);
    sign_extend(value, 13)
}

fn imm_j(word: u32) -> i64 {
    let value = (((word >> 31) & 1) << 20)
        | (((word >> 12) & 0xff) << 12)
        | (((word >> 20) & 1) << 11)
        | (((word >> 21) & 0x3ff) << 1);
    sign_extend(value, 21)
}

fn compressed_jump_offset(inst: u32) -> i64 {
    let value = (((inst >> 12) & 1) << 11)
        | (((inst >> 11) & 1) << 4)
        | (((inst >> 9) & 3) << 8)
        | (((inst >> 8) & 1) << 10)
        | (((inst >> 7) & 1) << 6)
        | (((inst >> 6) & 1) << 7)
        | (((inst >> 3) & 7) << 1)
        | (((inst >> 2) & 1) << 5);
    sign_extend(value, 12)
}

fn compressed_branch_offset(inst: u32) -> i64 {
    let value = (((inst >> 12) & 1) << 8)
        | (((inst >> 10) & 3) << 3)
        | (((inst >> 5) & 3) << 6)
        | (((inst >> 3) & 3) << 1)
        | (((inst >> 2) & 1) << 5);
    sign_extend(value, 9)
}

/// Raw fallback width for a panicking or malformed decoder step.
pub(super) fn fallback_len(bytes: &[u8], little_endian: bool) -> usize {
    if bytes.len() < 2 {
        return bytes.len().max(1);
    }
    if little_endian {
        match read_u16(bytes, true) {
            Some(value) if value & 0b11 != 0b11 => 2,
            _ => 4,
        }
    } else if bytes.len() >= 4 {
        match read_u32(bytes, false) {
            Some(word) if word & 0b11 == 0b11 => 4,
            _ => 2,
        }
    } else {
        2
    }
}

/// Decode one instruction starting at `bytes`, using `address` for PC-relative
/// control-flow targets. Returns the raw fallback step for unknown or
/// truncated input.
pub(super) fn decode(bytes: &[u8], address: u64, is_64: bool, little_endian: bool) -> DecodeStep {
    let Some(first) = read_u16(bytes, little_endian) else {
        return DecodeStep::Truncated;
    };
    if little_endian {
        if first & 0b11 != 0b11 {
            return match decode_compressed(u32::from(first), address, is_64) {
                Some(text) => DecodeStep::Instruction { len: 2, text },
                None => DecodeStep::Unknown { len: 2 },
            };
        }
        let Some(word) = read_u32(bytes, little_endian) else {
            return DecodeStep::Truncated;
        };
        return match decode_32(word, address, is_64) {
            Some(text) => DecodeStep::Instruction { len: 4, text },
            None => DecodeStep::Unknown { len: 4 },
        };
    }

    // For big-endian instruction streams the low opcode bits live in the
    // last byte of a 32-bit word. Prefer a full-word check when available and
    // fall back to a 16-bit parcel at the end of the section.
    if let Some(word) = read_u32(bytes, little_endian) {
        if word & 0b11 == 0b11 {
            return match decode_32(word, address, is_64) {
                Some(text) => DecodeStep::Instruction { len: 4, text },
                None => DecodeStep::Unknown { len: 4 },
            };
        }
    } else if first & 0b11 == 0b11 {
        return DecodeStep::Truncated;
    }
    match decode_compressed(u32::from(first), address, is_64) {
        Some(text) => DecodeStep::Instruction { len: 2, text },
        None => DecodeStep::Unknown { len: 2 },
    }
}

fn decode_32(word: u32, address: u64, is_64: bool) -> Option<String> {
    let opcode = word & 0x7f;
    let rd = (word >> 7) & 0x1f;
    let funct3 = (word >> 12) & 0x7;
    let rs1 = (word >> 15) & 0x1f;
    let rs2 = (word >> 20) & 0x1f;
    let funct7 = (word >> 25) & 0x7f;

    match opcode {
        0x37 => Some(format!("lui {}, 0x{:x}", reg(rd), (word >> 12) & 0xfffff)),
        0x17 => Some(format!("auipc {}, 0x{:x}", reg(rd), (word >> 12) & 0xfffff)),
        0x6f => {
            let target = address.wrapping_add(imm_j(word) as u64);
            if rd == 0 {
                Some(format!("j 0x{target:x}"))
            } else {
                Some(format!("jal {}, 0x{target:x}", reg(rd)))
            }
        }
        0x67 if funct3 == 0 => {
            let imm = imm_i(word);
            if rd == 0 && rs1 == 1 && imm == 0 {
                Some("ret".to_string())
            } else {
                Some(format!("jalr {}, {}({})", reg(rd), imm, reg(rs1)))
            }
        }
        0x63 => {
            let name = match funct3 {
                0 => "beq",
                1 => "bne",
                4 => "blt",
                5 => "bge",
                6 => "bltu",
                7 => "bgeu",
                _ => return None,
            };
            let target = address.wrapping_add(imm_b(word) as u64);
            Some(format!("{name} {}, {}, 0x{target:x}", reg(rs1), reg(rs2)))
        }
        0x03 => {
            let name = match funct3 {
                0 => "lb",
                1 => "lh",
                2 => "lw",
                3 if is_64 => "ld",
                4 => "lbu",
                5 => "lhu",
                6 if is_64 => "lwu",
                _ => return None,
            };
            Some(format!("{name} {}, {}({})", reg(rd), imm_i(word), reg(rs1)))
        }
        0x23 => {
            let name = match funct3 {
                0 => "sb",
                1 => "sh",
                2 => "sw",
                3 if is_64 => "sd",
                _ => return None,
            };
            Some(format!(
                "{name} {}, {}({})",
                reg(rs2),
                imm_s(word),
                reg(rs1)
            ))
        }
        0x07 => decode_load_fp(word, rd, funct3, rs1),
        0x13 => decode_op_imm(word, rd, funct3, rs1, is_64),
        0x1b if is_64 => decode_op_imm_32(word, rd, funct3, rs1),
        0x27 => decode_store_fp(word, funct3, rs1, rs2),
        0x33 => decode_op(rd, funct3, rs1, rs2, funct7),
        0x3b if is_64 => decode_op_32(word, rd, funct3, rs1, rs2, funct7),
        0x43 | 0x47 | 0x4b | 0x4f => decode_fp_fma(word, opcode, rd, funct3, rs1, rs2),
        0x53 => decode_op_fp(rd, funct3, rs1, rs2, funct7),
        0x57 => decode_vector(word, rd, funct3, rs1, rs2),
        0x0f => decode_fence(word, rd, funct3, rs1),
        0x73 => decode_system(word, rd, funct3, rs1),
        0x2f => decode_atomic(word, rd, funct3, rs1, rs2, is_64),
        _ => None,
    }
}

fn decode_load_fp(word: u32, rd: u32, funct3: u32, rs1: u32) -> Option<String> {
    let name = match funct3 {
        2 => "flw",
        3 => "fld",
        _ => return None,
    };
    Some(format!(
        "{name} {}, {}({})",
        freg(rd),
        imm_i(word),
        reg(rs1)
    ))
}

fn decode_store_fp(word: u32, funct3: u32, rs1: u32, rs2: u32) -> Option<String> {
    let name = match funct3 {
        2 => "fsw",
        3 => "fsd",
        _ => return None,
    };
    Some(format!(
        "{name} {}, {}({})",
        freg(rs2),
        imm_s(word),
        reg(rs1)
    ))
}

fn decode_fp_fma(
    word: u32,
    opcode: u32,
    rd: u32,
    funct3: u32,
    rs1: u32,
    rs2: u32,
) -> Option<String> {
    let rs3 = (word >> 27) & 0x1f;
    let fmt = match (word >> 25) & 0x3 {
        0 => "s",
        1 => "d",
        _ => return None,
    };
    let name = match opcode {
        0x43 => "fmadd",
        0x47 => "fmsub",
        0x4b => "nmsub",
        0x4f => "nmadd",
        _ => return None,
    };
    let rm = rounding_mode(funct3)?;
    Some(format!(
        "{name}.{fmt} {}, {}, {}, {}, {rm}",
        freg(rd),
        freg(rs1),
        freg(rs2),
        freg(rs3)
    ))
}

fn decode_op_fp(rd: u32, funct3: u32, rs1: u32, rs2: u32, funct7: u32) -> Option<String> {
    let suffix = match funct7 & 1 {
        0 => "s",
        _ => "d",
    };
    match funct7 {
        0x00 | 0x01 | 0x04 | 0x05 | 0x08 | 0x09 | 0x0c | 0x0d => {
            let name = match funct7 >> 2 {
                0x00 => "fadd",
                0x01 => "fsub",
                0x02 => "fmul",
                0x03 => "fdiv",
                _ => return None,
            };
            let rm = rounding_mode(funct3)?;
            Some(format!(
                "{name}.{suffix} {}, {}, {}, {rm}",
                freg(rd),
                freg(rs1),
                freg(rs2)
            ))
        }
        0x2c | 0x2d => {
            if rs2 != 0 {
                return None;
            }
            let rm = rounding_mode(funct3)?;
            Some(format!("fsqrt.{suffix} {}, {}, {rm}", freg(rd), freg(rs1)))
        }
        0x10 | 0x11 => {
            let name = match funct3 {
                0 => "fsgnj",
                1 => "fsgnjn",
                2 => "fsgnjx",
                _ => return None,
            };
            Some(format!(
                "{name}.{suffix} {}, {}, {}",
                freg(rd),
                freg(rs1),
                freg(rs2)
            ))
        }
        0x14 | 0x15 => {
            let name = match funct3 {
                0 => "fmin",
                1 => "fmax",
                _ => return None,
            };
            Some(format!(
                "{name}.{suffix} {}, {}, {}",
                freg(rd),
                freg(rs1),
                freg(rs2)
            ))
        }
        0x50 | 0x51 => {
            let name = match funct3 {
                0 => "fle",
                1 => "flt",
                2 => "feq",
                _ => return None,
            };
            Some(format!(
                "{name}.{suffix} {}, {}, {}",
                reg(rd),
                freg(rs1),
                freg(rs2)
            ))
        }
        0x60 | 0x61 => {
            let target = match rs2 {
                0 => "w",
                1 => "wu",
                2 => "l",
                3 => "lu",
                _ => return None,
            };
            let rm = rounding_mode(funct3)?;
            Some(format!(
                "fcvt.{target}.{suffix} {}, {}, {rm}",
                reg(rd),
                freg(rs1)
            ))
        }
        0x68 | 0x69 => {
            let source = match rs2 {
                0 => "w",
                1 => "wu",
                2 => "l",
                3 => "lu",
                _ => return None,
            };
            let rm = rounding_mode(funct3)?;
            Some(format!(
                "fcvt.{suffix}.{source} {}, {}, {rm}",
                freg(rd),
                reg(rs1)
            ))
        }
        0x20 | 0x21 => {
            if funct7 == 0x20 && rs2 == 1 {
                let rm = rounding_mode(funct3)?;
                Some(format!("fcvt.s.d {}, {}, {rm}", freg(rd), freg(rs1)))
            } else if funct7 == 0x21 && rs2 == 0 {
                let rm = rounding_mode(funct3)?;
                Some(format!("fcvt.d.s {}, {}, {rm}", freg(rd), freg(rs1)))
            } else {
                None
            }
        }
        0x70 | 0x71 => {
            if rs2 != 0 {
                return None;
            }
            match funct3 {
                0 if funct7 == 0x70 => Some(format!("fmv.x.w {}, {}", reg(rd), freg(rs1))),
                0 if funct7 == 0x71 => Some(format!("fmv.x.d {}, {}", reg(rd), freg(rs1))),
                1 => Some(format!("fclass.{suffix} {}, {}", reg(rd), freg(rs1))),
                _ => None,
            }
        }
        0x78 | 0x79 => {
            if rs2 != 0 || funct3 != 0 {
                return None;
            }
            let name = if funct7 == 0x78 { "fmv.w.x" } else { "fmv.d.x" };
            Some(format!("{name} {}, {}", freg(rd), reg(rs1)))
        }
        _ => None,
    }
}

fn decode_vector(word: u32, rd: u32, funct3: u32, rs1: u32, rs2: u32) -> Option<String> {
    if funct3 == 7 {
        if (word >> 25) == 0x40 {
            return Some(format!("vsetvl {}, {}, {}", reg(rd), reg(rs1), reg(rs2)));
        }
        if (word >> 30) == 0b11 {
            let vtype = (word >> 20) & 0x3ff;
            return Some(format!("vsetivli {}, {}, 0x{vtype:x}", reg(rd), rs1 & 0x1f));
        }
        if word & 0x8000_0000 == 0 {
            let vtype = (word >> 20) & 0x7ff;
            return Some(format!("vsetvli {}, {}, 0x{vtype:x}", reg(rd), reg(rs1)));
        }
        return None;
    }
    let suffix = match funct3 {
        0 => "vv",
        3 => "vi",
        4 => "vx",
        _ => return None,
    };
    let funct6 = (word >> 26) & 0x3f;
    let name = match funct6 {
        0x00 => "vadd",
        0x02 if funct3 != 3 => "vsub",
        0x03 if funct3 != 0 => "vrsub",
        0x04 => "vminu",
        0x05 => "vmin",
        0x06 => "vmaxu",
        0x07 => "vmax",
        0x09 => "vand",
        0x0a => "vor",
        0x0b => "vxor",
        0x0c => "vrgather",
        0x25 => "vsll",
        0x28 => "vsrl",
        0x29 => "vsra",
        _ => return None,
    };
    let source = match funct3 {
        0 => format!("v{}", rs1 & 0x1f),
        3 => sign_extend((word >> 15) & 0x1f, 5).to_string(),
        _ => reg(rs1).to_string(),
    };
    let mask = if (word >> 25) & 1 == 0 { ", v0.t" } else { "" };
    Some(format!(
        "{name}.{suffix} v{}, v{}, {source}{mask}",
        rd & 0x1f,
        rs2 & 0x1f
    ))
}

fn decode_op_imm(word: u32, rd: u32, funct3: u32, rs1: u32, is_64: bool) -> Option<String> {
    let imm = (word >> 20) & 0xfff;
    if funct3 == 1 {
        let (top, shamt) = if is_64 {
            (imm >> 6, imm & 0x3f)
        } else {
            (imm >> 5, imm & 0x1f)
        };
        if top != 0 {
            return None;
        }
        return Some(format!("slli {}, {}, {shamt}", reg(rd), reg(rs1)));
    }
    if funct3 == 5 {
        let (top, shamt) = if is_64 {
            (imm >> 6, imm & 0x3f)
        } else {
            (imm >> 5, imm & 0x1f)
        };
        let name = match top {
            0 => "srli",
            0x10 if is_64 => "srai",
            0x20 if !is_64 => "srai",
            0x18 if is_64 => "rori",
            0x30 if !is_64 => "rori",
            _ => return None,
        };
        return Some(format!("{name} {}, {}, {shamt}", reg(rd), reg(rs1)));
    }
    let name = match funct3 {
        0 => "addi",
        2 => "slti",
        3 => "sltiu",
        4 => "xori",
        6 => "ori",
        7 => "andi",
        _ => return None,
    };
    Some(format!("{name} {}, {}, {}", reg(rd), reg(rs1), imm_i(word)))
}

fn decode_op_imm_32(word: u32, rd: u32, funct3: u32, rs1: u32) -> Option<String> {
    let imm = (word >> 20) & 0xfff;
    match funct3 {
        0 => Some(format!("addiw {}, {}, {}", reg(rd), reg(rs1), imm_i(word))),
        1 => {
            if imm >> 5 != 0 {
                return None;
            }
            Some(format!("slliw {}, {}, {}", reg(rd), reg(rs1), imm & 0x1f))
        }
        5 => {
            let name = match imm >> 5 {
                0 => "srliw",
                0x20 => "sraiw",
                _ => return None,
            };
            Some(format!("{name} {}, {}, {}", reg(rd), reg(rs1), imm & 0x1f))
        }
        _ => None,
    }
}

fn decode_op(rd: u32, funct3: u32, rs1: u32, rs2: u32, funct7: u32) -> Option<String> {
    let name = match funct7 {
        0x00 => match funct3 {
            0 => "add",
            1 => "sll",
            2 => "slt",
            3 => "sltu",
            4 => "xor",
            5 => "srl",
            6 => "or",
            7 => "and",
            _ => return None,
        },
        0x20 => match funct3 {
            0 => "sub",
            5 => "sra",
            _ => return None,
        },
        0x01 => match funct3 {
            0 => "mul",
            1 => "mulh",
            2 => "mulhsu",
            3 => "mulhu",
            4 => "div",
            5 => "divu",
            6 => "rem",
            7 => "remu",
            _ => return None,
        },
        0x30 if funct3 == 5 => "ror",
        _ => return None,
    };
    Some(format!("{name} {}, {}, {}", reg(rd), reg(rs1), reg(rs2)))
}

fn decode_op_32(
    _word: u32,
    rd: u32,
    funct3: u32,
    rs1: u32,
    rs2: u32,
    funct7: u32,
) -> Option<String> {
    let name = match (funct7, funct3) {
        (0x00, 0) => "addw",
        (0x00, 1) => "sllw",
        (0x00, 5) => "srlw",
        (0x20, 0) => "subw",
        (0x20, 5) => "sraw",
        (0x01, 0) => "mulw",
        (0x01, 4) => "divw",
        (0x01, 5) => "divuw",
        (0x01, 6) => "remw",
        (0x01, 7) => "remuw",
        (0x30, 5) => "rorw",
        _ => return None,
    };
    Some(format!("{name} {}, {}, {}", reg(rd), reg(rs1), reg(rs2)))
}

fn fence_perm(bits: u32) -> String {
    let mut value = String::new();
    if bits & 8 != 0 {
        value.push('i');
    }
    if bits & 4 != 0 {
        value.push('o');
    }
    if bits & 2 != 0 {
        value.push('r');
    }
    if bits & 1 != 0 {
        value.push('w');
    }
    if value.is_empty() {
        value.push('0');
    }
    value
}

fn decode_fence(word: u32, rd: u32, funct3: u32, rs1: u32) -> Option<String> {
    if rd != 0 || rs1 != 0 {
        return None;
    }
    let imm = (word >> 20) & 0xfff;
    match funct3 {
        0 => {
            let pred = (imm >> 4) & 0xf;
            let succ = imm & 0xf;
            Some(format!("fence {}, {}", fence_perm(pred), fence_perm(succ)))
        }
        1 if imm == 0 => Some("fence.i".to_string()),
        _ => None,
    }
}

fn decode_system(word: u32, rd: u32, funct3: u32, rs1: u32) -> Option<String> {
    if funct3 == 0 {
        let imm = (word >> 20) & 0xfff;
        if rd == 0 && (imm >> 5) == 0x09 {
            let rs2 = imm & 0x1f;
            return Some(format!("sfence.vma {}, {}", reg(rs1), reg(rs2)));
        }
        if rd == 0 && rs1 == 0 {
            return match imm {
                0x000 => Some("ecall".to_string()),
                0x001 => Some("ebreak".to_string()),
                0x002 => Some("uret".to_string()),
                0x102 => Some("sret".to_string()),
                0x302 => Some("mret".to_string()),
                0x105 => Some("wfi".to_string()),
                _ => None,
            };
        }
        return None;
    }
    let csr = (word >> 20) & 0xfff;
    let name = match funct3 {
        1 => "csrrw",
        2 => "csrrs",
        3 => "csrrc",
        5 => "csrrwi",
        6 => "csrrsi",
        7 => "csrrci",
        _ => return None,
    };
    if funct3 >= 5 {
        Some(format!("{name} {}, 0x{csr:03x}, {rs1}", reg(rd)))
    } else {
        Some(format!("{name} {}, 0x{csr:03x}, {}", reg(rd), reg(rs1)))
    }
}

fn decode_atomic(
    word: u32,
    rd: u32,
    funct3: u32,
    rs1: u32,
    rs2: u32,
    is_64: bool,
) -> Option<String> {
    let width = match funct3 {
        2 => "w",
        3 if is_64 => "d",
        _ => return None,
    };
    let funct5 = (word >> 27) & 0x1f;
    let suffix = match ((word >> 26) & 1 != 0, (word >> 25) & 1 != 0) {
        (false, false) => "",
        (true, false) => ".aq",
        (false, true) => ".rl",
        (true, true) => ".aqrl",
    };
    let name = match funct5 {
        0x02 => "lr",
        0x03 => "sc",
        0x01 => "amoswap",
        0x00 => "amoadd",
        0x04 => "amoxor",
        0x0c => "amoand",
        0x08 => "amoor",
        0x10 => "amomin",
        0x14 => "amomax",
        0x18 => "amominu",
        0x1c => "amomaxu",
        _ => return None,
    };
    if funct5 == 0x02 {
        if rs2 != 0 {
            return None;
        }
        Some(format!(
            "{name}.{width}{suffix} {}, ({})",
            reg(rd),
            reg(rs1)
        ))
    } else {
        Some(format!(
            "{name}.{width}{suffix} {}, {}, ({})",
            reg(rd),
            reg(rs2),
            reg(rs1)
        ))
    }
}

fn decode_compressed(inst: u32, address: u64, is_64: bool) -> Option<String> {
    let quadrant = inst & 0b11;
    let funct3 = (inst >> 13) & 0x7;
    match quadrant {
        0 => decode_compressed_q0(inst, funct3, is_64),
        1 => decode_compressed_q1(inst, funct3, address, is_64),
        2 => decode_compressed_q2(inst, funct3, is_64),
        _ => None,
    }
}

fn compressed_imm6(inst: u32) -> i64 {
    let value = ((inst >> 2) & 0x1f) | (((inst >> 12) & 1) << 5);
    sign_extend(value, 6)
}

fn decode_compressed_q0(inst: u32, funct3: u32, is_64: bool) -> Option<String> {
    let rd = 8 + ((inst >> 2) & 0x7);
    let rs1 = 8 + ((inst >> 7) & 0x7);
    if funct3 == 0 {
        let imm = (((inst >> 7) & 0xf) << 6)
            | (((inst >> 11) & 0x3) << 4)
            | (((inst >> 5) & 1) << 3)
            | (((inst >> 6) & 1) << 2);
        if imm == 0 {
            return None;
        }
        return Some(format!("addi {}, sp, {imm}", reg(rd)));
    }
    let uimm_w = (((inst >> 10) & 0x7) << 3) | (((inst >> 6) & 1) << 2) | (((inst >> 5) & 1) << 6);
    let uimm_d = (((inst >> 10) & 0x7) << 3) | (((inst >> 5) & 3) << 6);
    match funct3 {
        2 => Some(format!("lw {}, {uimm_w}({})", reg(rd), reg(rs1))),
        6 => Some(format!("sw {}, {uimm_w}({})", reg(rd), reg(rs1))),
        3 if is_64 => Some(format!("ld {}, {uimm_d}({})", reg(rd), reg(rs1))),
        7 if is_64 => Some(format!("sd {}, {uimm_d}({})", reg(rd), reg(rs1))),
        _ => None,
    }
}

fn decode_compressed_addi16sp(inst: u32) -> i64 {
    let value = (((inst >> 12) & 1) << 9)
        | (((inst >> 3) & 0x3) << 7)
        | (((inst >> 5) & 1) << 6)
        | (((inst >> 2) & 1) << 5)
        | (((inst >> 6) & 1) << 4);
    sign_extend(value, 10)
}

fn decode_compressed_q1(inst: u32, funct3: u32, address: u64, is_64: bool) -> Option<String> {
    let rd = (inst >> 7) & 0x1f;
    match funct3 {
        0 => {
            let imm = compressed_imm6(inst);
            if rd == 0 {
                if imm == 0 {
                    return Some("nop".to_string());
                }
                return Some(format!("addi zero, zero, {imm}"));
            }
            Some(format!("addi {}, {}, {imm}", reg(rd), reg(rd)))
        }
        1 if is_64 => {
            if rd == 0 {
                return None;
            }
            let imm = compressed_imm6(inst);
            Some(format!("addiw {}, {}, {imm}", reg(rd), reg(rd)))
        }
        1 => {
            let target = address.wrapping_add(compressed_jump_offset(inst) as u64);
            Some(format!("jal ra, 0x{target:x}"))
        }
        2 => {
            if rd == 0 {
                return None;
            }
            let imm = compressed_imm6(inst);
            Some(format!("addi {}, zero, {imm}", reg(rd)))
        }
        3 => {
            if rd == 2 {
                let imm = decode_compressed_addi16sp(inst);
                if imm == 0 {
                    return None;
                }
                return Some(format!("addi sp, sp, {imm}"));
            }
            let imm = ((inst >> 2) & 0x1f) | (((inst >> 12) & 1) << 5);
            if rd == 0 || imm == 0 {
                return None;
            }
            Some(format!("lui {}, 0x{imm:x}", reg(rd)))
        }
        4 => decode_compressed_alu(inst, is_64),
        5 => {
            let target = address.wrapping_add(compressed_jump_offset(inst) as u64);
            Some(format!("j 0x{target:x}"))
        }
        6 => {
            let rs1 = 8 + ((inst >> 7) & 0x7);
            let target = address.wrapping_add(compressed_branch_offset(inst) as u64);
            Some(format!("beq {}, zero, 0x{target:x}", reg(rs1)))
        }
        7 => {
            let rs1 = 8 + ((inst >> 7) & 0x7);
            let target = address.wrapping_add(compressed_branch_offset(inst) as u64);
            Some(format!("bne {}, zero, 0x{target:x}", reg(rs1)))
        }
        _ => None,
    }
}

fn decode_compressed_alu(inst: u32, is_64: bool) -> Option<String> {
    let rd = 8 + ((inst >> 7) & 0x7);
    let rs2 = 8 + ((inst >> 2) & 0x7);
    let high_shift = (inst >> 12) & 1;
    if !is_64 && high_shift != 0 && matches!((inst >> 10) & 0x3, 0 | 1) {
        return None;
    }
    match (inst >> 10) & 0x3 {
        0 => {
            let shamt = (high_shift << 5) | ((inst >> 2) & 0x1f);
            Some(format!("srli {}, {}, {shamt}", reg(rd), reg(rd)))
        }
        1 => {
            let shamt = (high_shift << 5) | ((inst >> 2) & 0x1f);
            Some(format!("srai {}, {}, {shamt}", reg(rd), reg(rd)))
        }
        2 => {
            let imm = compressed_imm6(inst);
            Some(format!("andi {}, {}, {imm}", reg(rd), reg(rd)))
        }
        3 => {
            let name = match (inst >> 5) & 0x3 {
                0 => "sub",
                1 => "xor",
                2 => "or",
                3 => "and",
                _ => return None,
            };
            Some(format!("{name} {}, {}, {}", reg(rd), reg(rd), reg(rs2)))
        }
        _ => None,
    }
}

fn decode_compressed_q2(inst: u32, funct3: u32, is_64: bool) -> Option<String> {
    let rd = (inst >> 7) & 0x1f;
    let rs2 = (inst >> 2) & 0x1f;
    match funct3 {
        0 => {
            if rd == 0 {
                return None;
            }
            let high_shift = (inst >> 12) & 1;
            if !is_64 && high_shift != 0 {
                return None;
            }
            let shamt = (high_shift << 5) | ((inst >> 2) & 0x1f);
            Some(format!("slli {}, {}, {shamt}", reg(rd), reg(rd)))
        }
        2 => {
            if rd == 0 {
                return None;
            }
            let imm =
                (((inst >> 12) & 1) << 5) | (((inst >> 4) & 0x7) << 2) | (((inst >> 2) & 0x3) << 6);
            Some(format!("lw {}, {imm}(sp)", reg(rd)))
        }
        3 if is_64 => {
            if rd == 0 {
                return None;
            }
            let imm =
                (((inst >> 12) & 1) << 5) | (((inst >> 5) & 0x3) << 3) | (((inst >> 2) & 0x7) << 6);
            Some(format!("ld {}, {imm}(sp)", reg(rd)))
        }
        4 => {
            let bit12 = (inst >> 12) & 1;
            let rs1 = (inst >> 7) & 0x1f;
            if bit12 == 0 {
                if rs2 == 0 {
                    if rs1 == 0 {
                        return None;
                    }
                    if rs1 == 1 {
                        return Some("ret".to_string());
                    }
                    return Some(format!("jalr zero, 0({})", reg(rs1)));
                }
                if rd == 0 {
                    return None;
                }
                return Some(format!("add {}, zero, {}", reg(rd), reg(rs2)));
            }
            if rs1 == 0 && rs2 == 0 {
                return Some("ebreak".to_string());
            }
            if rs2 == 0 {
                if rs1 == 0 {
                    return None;
                }
                return Some(format!("jalr ra, 0({})", reg(rs1)));
            }
            if rd == 0 {
                return None;
            }
            Some(format!("add {}, {}, {}", reg(rd), reg(rd), reg(rs2)))
        }
        6 => {
            let imm = (((inst >> 9) & 0xf) << 2) | (((inst >> 7) & 0x3) << 6);
            Some(format!("sw {}, {imm}(sp)", reg(rs2)))
        }
        7 if is_64 => {
            let imm = (((inst >> 10) & 0x7) << 3) | (((inst >> 7) & 0x7) << 6);
            Some(format!("sd {}, {imm}(sp)", reg(rs2)))
        }
        _ => None,
    }
}
