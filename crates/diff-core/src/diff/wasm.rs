use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

const MAGIC: &[u8] = b"\0asm";

/// Parse a WebAssembly binary into a deterministic semantic model.
///
/// The model exposes types, imports, exports, function type indices, code body
/// digests, globals (including initializer digests), table element types,
/// memory flags, tag definitions, data/element segments and custom sections.
/// This keeps diffs stable across harmless section ordering changes while
/// still locating code, initializer, segment and export changes.
pub fn parse_wasm(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 8 || !bytes.starts_with(MAGIC) {
        return Err("invalid WebAssembly magic".to_string());
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != 1 {
        return Err(format!("unsupported WebAssembly version {version}"));
    }

    let mut reader = Reader::new(&bytes[8..]);
    let mut types = Vec::new();
    let mut imports = Vec::new();
    let mut functions = Vec::new();
    let mut tables = Vec::new();
    let mut memories = Vec::new();
    let mut globals = Vec::new();
    let mut exports = Vec::new();
    let mut code = Vec::new();
    let mut custom_sections = Vec::new();
    let mut tags = Vec::new();
    let mut start = None;
    let mut data_section = None;
    let mut element_section = None;
    let mut data_count = None;
    let mut data_segment_count = 0u32;
    let mut export_names = BTreeSet::new();
    let mut imported_functions = 0u64;
    let mut imported_tables = 0u64;
    let mut imported_memories = 0u64;
    let mut imported_globals = 0u64;
    let mut imported_tags = 0u64;
    let mut seen_sections = [false; 14];
    let mut last_section_order = 0u8;

    while reader.remaining() > 0 {
        let id = reader.u8()?;
        let size = reader.uleb()? as usize;
        let payload = reader.bytes(size)?;
        if id != 0 {
            let order = section_order(id)?;
            if seen_sections[id as usize] {
                return Err(format!("duplicate WebAssembly section id {id}"));
            }
            seen_sections[id as usize] = true;
            if order <= last_section_order {
                return Err(format!("WebAssembly section id {id} is out of order"));
            }
            last_section_order = order;
        }
        let mut section = Reader::new(payload);
        match id {
            0 => {
                let name = section.name()?;
                let rest = section.remaining_bytes();
                custom_sections.push(json!({
                    "name": name,
                    "size": rest.len(),
                    "digest": format!("{:016x}", fnv1a64(rest)),
                }));
            }
            1 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    let form = section.u8()?;
                    if form != 0x60 {
                        return Err(format!("unsupported WebAssembly type form {form:#x}"));
                    }
                    let params = section.valtypes()?;
                    let results = section.valtypes()?;
                    types.push(json!({"params": params, "results": results}));
                }
                section.finish()?;
            }
            2 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    let module = section.name()?;
                    let name = section.name()?;
                    let kind = section.u8()?;
                    let mut import = Map::new();
                    import.insert("module".to_string(), Value::String(module));
                    import.insert("name".to_string(), Value::String(name));
                    match kind {
                        0 => {
                            imported_functions += 1;
                            import.insert("kind".to_string(), Value::String("function".into()));
                            import.insert("type".to_string(), Value::from(section.uleb()?));
                        }
                        1 => {
                            imported_tables += 1;
                            import.insert("kind".to_string(), Value::String("table".into()));
                            import.insert("element".to_string(), Value::String(section.reftype()?));
                            import.insert("limits".to_string(), section.table_limits()?);
                        }
                        2 => {
                            imported_memories += 1;
                            import.insert("kind".to_string(), Value::String("memory".into()));
                            import.insert("limits".to_string(), section.memory_limits()?);
                        }
                        3 => {
                            imported_globals += 1;
                            import.insert("kind".to_string(), Value::String("global".into()));
                            import.insert("type".to_string(), Value::String(section.valtype()?));
                            import
                                .insert("mutable".to_string(), Value::Bool(section.mutability()?));
                        }
                        4 => {
                            imported_tags += 1;
                            import.insert("kind".to_string(), Value::String("tag".into()));
                            let attribute = section.u8()?;
                            if attribute != 0 {
                                return Err(format!(
                                    "invalid WebAssembly tag attribute {attribute}"
                                ));
                            }
                            import.insert("type".to_string(), Value::from(section.uleb()?));
                        }
                        other => {
                            return Err(format!("unsupported WebAssembly import kind {other}"));
                        }
                    }
                    imports.push(Value::Object(import));
                }
                section.finish()?;
            }
            3 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    functions.push(Value::from(section.uleb()?));
                }
                section.finish()?;
            }
            4 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    tables.push(section.table()?);
                }
                section.finish()?;
            }
            5 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    memories.push(section.memory_limits()?);
                }
                section.finish()?;
            }
            6 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    let valtype = section.valtype()?;
                    let mutable = section.mutability()?;
                    let init = section.const_expr()?;
                    globals.push(json!({
                        "type": valtype,
                        "mutable": mutable,
                        "init": init,
                    }));
                }
                section.finish()?;
            }
            7 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    let name = section.name()?;
                    if !export_names.insert(name.clone()) {
                        return Err(format!("duplicate WebAssembly export name {name:?}"));
                    }
                    let kind = section.u8()?;
                    let index = section.uleb()?;
                    exports.push(json!({
                        "name": name,
                        "kind": export_kind(kind)?,
                        "index": index,
                    }));
                }
                section.finish()?;
            }
            8 => {
                start = Some(Value::from(section.uleb()?));
                section.finish()?;
            }
            9 => {
                let raw_size = payload.len();
                let raw_digest = format!("{:016x}", fnv1a64(payload));
                let count = section.uleb()?;
                let mut segments = Vec::new();
                for _ in 0..count {
                    segments.push(section.element_segment()?);
                }
                section.finish()?;
                element_section = Some(json!({
                    "size": raw_size,
                    "digest": raw_digest,
                    "count": count,
                    "segments": segments,
                }));
            }
            10 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    let size = section.uleb()? as usize;
                    let body = section.bytes(size)?;
                    code.push(json!({
                        "size": size,
                        "digest": format!("{:016x}", fnv1a64(body)),
                    }));
                }
                section.finish()?;
            }
            11 => {
                let raw_size = payload.len();
                let raw_digest = format!("{:016x}", fnv1a64(payload));
                let count = section.uleb()?;
                let mut segments = Vec::new();
                for _ in 0..count {
                    segments.push(section.data_segment()?);
                }
                section.finish()?;
                data_segment_count = count;
                data_section = Some(json!({
                    "size": raw_size,
                    "digest": raw_digest,
                    "count": count,
                    "segments": segments,
                }));
            }
            12 => {
                data_count = Some(section.uleb()?);
                section.finish()?;
            }
            13 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    let attribute = section.u8()?;
                    if attribute != 0 {
                        return Err(format!("invalid WebAssembly tag attribute {attribute}"));
                    }
                    tags.push(Value::from(section.uleb()?));
                }
                section.finish()?;
            }
            other => {
                return Err(format!("unsupported WebAssembly section id {other}"));
            }
        }
    }

    if functions.len() != code.len() {
        return Err(format!(
            "WebAssembly function section has {} entries but code section has {}",
            functions.len(),
            code.len()
        ));
    }
    if let Some(count) = data_count
        && count != data_segment_count
    {
        return Err(format!(
            "WebAssembly data count section has {count} but data section has {data_segment_count} segments"
        ));
    }

    let type_count = types.len() as u64;
    for import in &imports {
        if matches!(import["kind"].as_str(), Some("function") | Some("tag")) {
            let type_index = import["type"].as_u64().unwrap_or(u64::MAX);
            if type_index >= type_count {
                return Err(format!(
                    "WebAssembly import type index {type_index} out of bounds"
                ));
            }
        }
    }
    for type_index in &functions {
        let index = type_index.as_u64().unwrap_or(u64::MAX);
        if index >= type_count {
            return Err(format!(
                "WebAssembly function type index {index} out of bounds"
            ));
        }
    }
    for type_index in &tags {
        let index = type_index.as_u64().unwrap_or(u64::MAX);
        if index >= type_count {
            return Err(format!("WebAssembly tag type index {index} out of bounds"));
        }
    }
    let total_functions = imported_functions + functions.len() as u64;
    let total_tables = imported_tables + tables.len() as u64;
    let total_memories = imported_memories + memories.len() as u64;
    let total_globals = imported_globals + globals.len() as u64;
    let total_tags = imported_tags + tags.len() as u64;
    for export in &exports {
        let kind = export["kind"].as_str().unwrap_or_default();
        let index = export["index"].as_u64().unwrap_or(u64::MAX);
        let limit = match kind {
            "function" => total_functions,
            "table" => total_tables,
            "memory" => total_memories,
            "global" => total_globals,
            "tag" => total_tags,
            _ => 0,
        };
        if index >= limit {
            return Err(format!(
                "WebAssembly export index {index} out of bounds for {kind}"
            ));
        }
    }
    if let Some(start) = &start {
        let index = start.as_u64().unwrap_or(u64::MAX);
        if index >= total_functions {
            return Err(format!(
                "WebAssembly start function index {index} out of bounds"
            ));
        }
    }

    exports.sort_by(|left, right| {
        left["name"]
            .as_str()
            .cmp(&right["name"].as_str())
            .then(left["kind"].as_str().cmp(&right["kind"].as_str()))
            .then(left["index"].as_u64().cmp(&right["index"].as_u64()))
    });
    custom_sections.sort_by(|left, right| {
        left["name"]
            .as_str()
            .cmp(&right["name"].as_str())
            .then(left["size"].as_u64().cmp(&right["size"].as_u64()))
            .then(left["digest"].as_str().cmp(&right["digest"].as_str()))
    });

    Ok(json!({
        "format": "wasm",
        "version": version,
        "types": types,
        "imports": imports,
        "functions": functions,
        "tables": tables,
        "memories": memories,
        "globals": globals,
        "tags": tags,
        "exports": exports,
        "start": start,
        "code": code,
        "custom_sections": custom_sections,
        "data": data_section,
        "elements": element_section,
        "data_count": data_count,
    }))
}

fn section_order(id: u8) -> Result<u8, String> {
    Ok(match id {
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 5,
        13 => 6,
        6 => 7,
        7 => 8,
        8 => 9,
        9 => 10,
        12 => 11,
        10 => 12,
        11 => 13,
        other => return Err(format!("unsupported WebAssembly section id {other}")),
    })
}

fn export_kind(kind: u8) -> Result<&'static str, String> {
    Ok(match kind {
        0 => "function",
        1 => "table",
        2 => "memory",
        3 => "global",
        4 => "tag",
        other => return Err(format!("unsupported WebAssembly export kind {other}")),
    })
}

fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.position)
    }

    fn remaining_bytes(&self) -> &'a [u8] {
        &self.data[self.position..]
    }

    fn finish(&self) -> Result<(), String> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err(format!(
                "trailing {} bytes in WebAssembly section",
                self.remaining()
            ))
        }
    }

    fn u8(&mut self) -> Result<u8, String> {
        let byte = *self
            .data
            .get(self.position)
            .ok_or_else(|| "truncated WebAssembly".to_string())?;
        self.position += 1;
        Ok(byte)
    }

    fn bytes(&mut self, count: usize) -> Result<&'a [u8], String> {
        let end = self
            .position
            .checked_add(count)
            .ok_or_else(|| "WebAssembly size overflow".to_string())?;
        let slice = self
            .data
            .get(self.position..end)
            .ok_or_else(|| "truncated WebAssembly".to_string())?;
        self.position = end;
        Ok(slice)
    }

    fn uleb(&mut self) -> Result<u32, String> {
        let mut value = 0u32;
        for index in 0..5 {
            let byte = self.u8()?;
            if index == 4 {
                if byte & 0xf0 != 0 {
                    return Err("invalid WebAssembly LEB128".to_string());
                }
                value |= u32::from(byte) << 28;
                return Ok(value);
            }
            value |= u32::from(byte & 0x7f) << (7 * index);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("WebAssembly LEB128 is too long".to_string())
    }

    fn uleb64(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        for index in 0..10 {
            let byte = self.u8()?;
            if index == 9 {
                if byte & 0xfe != 0 {
                    return Err("invalid WebAssembly LEB128".to_string());
                }
                value |= u64::from(byte) << 63;
                return Ok(value);
            }
            value |= u64::from(byte & 0x7f) << (7 * index);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("WebAssembly LEB128 is too long".to_string())
    }

    fn sleb(&mut self, bits: u32) -> Result<(), String> {
        debug_assert!(bits > 0 && bits <= 64);
        let max_bytes = bits.div_ceil(7);
        for index in 0..max_bytes {
            let byte = self.u8()?;
            if index + 1 == max_bytes {
                if byte & 0x80 != 0 {
                    return Err("invalid WebAssembly signed LEB128".to_string());
                }
                let used = bits - 7 * index;
                if used < 7 {
                    let upper = byte & 0x7f;
                    let used_mask = (1u8 << used) - 1;
                    let unused_mask = 0x7f & !used_mask;
                    let sign_bit = 1u8 << (used - 1);
                    let negative = upper & sign_bit != 0;
                    let unused = upper & unused_mask;
                    if (!negative && unused != 0) || (negative && unused != unused_mask) {
                        return Err("invalid WebAssembly signed LEB128".to_string());
                    }
                }
                return Ok(());
            }
            if byte & 0x80 == 0 {
                return Ok(());
            }
        }
        Err("WebAssembly signed LEB128 is too long".to_string())
    }

    fn name(&mut self) -> Result<String, String> {
        let length = self.uleb()? as usize;
        let bytes = self.bytes(length)?;
        let text = std::str::from_utf8(bytes)
            .map_err(|_| "invalid UTF-8 in WebAssembly name".to_string())?;
        Ok(text.to_string())
    }

    fn valtypes(&mut self) -> Result<Vec<Value>, String> {
        let count = self.uleb()?;
        let mut value = Vec::with_capacity((count as usize).min(self.remaining()));
        for _ in 0..count {
            value.push(Value::String(self.valtype()?));
        }
        Ok(value)
    }

    fn valtype(&mut self) -> Result<String, String> {
        let byte = self.u8()?;
        self.valtype_from_byte(byte)
    }

    fn reftype(&mut self) -> Result<String, String> {
        let byte = self.u8()?;
        let name = self.valtype_from_byte(byte)?;
        if name.ends_with("ref") {
            Ok(name)
        } else {
            Err(format!("invalid WebAssembly reference type {byte:#x}"))
        }
    }

    fn valtype_from_byte(&self, byte: u8) -> Result<String, String> {
        Ok(match byte {
            0x7f => "i32",
            0x7e => "i64",
            0x7d => "f32",
            0x7c => "f64",
            0x7b => "v128",
            0x70 => "funcref",
            0x6f => "externref",
            0x6e => "anyref",
            0x6d => "eqref",
            0x6c => "i31ref",
            0x6b => "structref",
            0x6a => "arrayref",
            0x69 => "exnref",
            other => return Err(format!("unsupported WebAssembly value type {other:#x}")),
        }
        .to_string())
    }

    fn mutability(&mut self) -> Result<bool, String> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(format!("invalid WebAssembly mutability {other:#x}")),
        }
    }

    fn table(&mut self) -> Result<Value, String> {
        let first = self.u8()?;
        let (element, has_init) = if first == 0x40 {
            if self.u8()? != 0 {
                return Err("invalid WebAssembly table initializer prefix".to_string());
            }
            (self.reftype()?, true)
        } else {
            let name = self.valtype_from_byte(first)?;
            if !name.ends_with("ref") {
                return Err(format!("invalid WebAssembly table element type {first:#x}"));
            }
            (name, false)
        };
        let Value::Object(mut table) = self.table_limits()? else {
            return Err("WebAssembly table limits are not an object".to_string());
        };
        table.insert("element".to_string(), Value::String(element));
        if has_init {
            table.insert("init".to_string(), self.const_expr()?);
        }
        Ok(Value::Object(table))
    }

    fn table_limits(&mut self) -> Result<Value, String> {
        let flags = self.u8()?;
        if flags & !0x1 != 0 {
            return Err(format!(
                "unsupported WebAssembly table limits flags {flags:#x}"
            ));
        }
        let min = u64::from(self.uleb()?);
        let max = if flags & 1 != 0 {
            Some(u64::from(self.uleb()?))
        } else {
            None
        };
        if let Some(max) = max
            && max < min
        {
            return Err("WebAssembly table maximum is smaller than minimum".to_string());
        }
        Ok(json!({"min": min, "max": max}))
    }

    fn memory_limits(&mut self) -> Result<Value, String> {
        let flags = self.u8()?;
        if flags & !0x7 != 0 {
            return Err(format!(
                "unsupported WebAssembly memory limits flags {flags:#x}"
            ));
        }
        let has_max = flags & 1 != 0;
        let shared = flags & 2 != 0;
        let memory64 = flags & 4 != 0;
        if shared && !has_max {
            return Err("shared WebAssembly memory requires a maximum".to_string());
        }
        let min = self.limit(memory64)?;
        let max = if has_max {
            Some(self.limit(memory64)?)
        } else {
            None
        };
        if let Some(max) = max
            && max < min
        {
            return Err("WebAssembly memory maximum is smaller than minimum".to_string());
        }
        if !memory64 && (min > 65_536 || max.is_some_and(|maximum| maximum > 65_536)) {
            return Err("WebAssembly memory limit exceeds 65536 pages".to_string());
        }
        let mut value = Map::new();
        value.insert("min".to_string(), Value::from(min));
        value.insert(
            "max".to_string(),
            max.map(Value::from).unwrap_or(Value::Null),
        );
        if shared {
            value.insert("shared".to_string(), Value::Bool(true));
        }
        if memory64 {
            value.insert("memory64".to_string(), Value::Bool(true));
        }
        Ok(Value::Object(value))
    }

    fn limit(&mut self, wide: bool) -> Result<u64, String> {
        if wide {
            self.uleb64()
        } else {
            Ok(u64::from(self.uleb()?))
        }
    }

    fn func_indices(&mut self) -> Result<Vec<Value>, String> {
        let count = self.uleb()?;
        let mut items = Vec::with_capacity((count as usize).min(self.remaining()));
        for _ in 0..count {
            items.push(Value::from(self.uleb()?));
        }
        Ok(items)
    }

    fn expr_indices(&mut self) -> Result<Vec<Value>, String> {
        let count = self.uleb()?;
        let mut items = Vec::with_capacity((count as usize).min(self.remaining()));
        for _ in 0..count {
            items.push(self.const_expr()?);
        }
        Ok(items)
    }

    fn const_expr(&mut self) -> Result<Value, String> {
        let start = self.position;
        loop {
            let opcode = self.u8()?;
            match opcode {
                0x0b => break,
                0x23 => {
                    self.uleb()?;
                }
                0x41 => self.sleb(32)?,
                0x42 => self.sleb(64)?,
                0x43 => {
                    self.bytes(4)?;
                }
                0x44 => {
                    self.bytes(8)?;
                }
                0x45..=0xc4 => {}
                0xd0 => self.sleb(33)?,
                0xd1 => {}
                0xd2 => {
                    self.uleb()?;
                }
                0xfd => {
                    let subopcode = self.uleb()?;
                    if subopcode != 12 {
                        return Err(format!(
                            "unsupported WebAssembly SIMD constant expression opcode {subopcode}"
                        ));
                    }
                    self.bytes(16)?;
                }
                other => {
                    return Err(format!(
                        "unsupported WebAssembly constant expression opcode {other:#x}"
                    ));
                }
            }
        }
        let raw = &self.data[start..self.position];
        Ok(json!({
            "size": raw.len(),
            "digest": format!("{:016x}", fnv1a64(raw)),
        }))
    }

    fn data_segment(&mut self) -> Result<Value, String> {
        let mode = self.uleb()?;
        match mode {
            0 => {
                let offset = self.const_expr()?;
                let (size, digest) = self.byte_vector()?;
                Ok(json!({
                    "mode": "active",
                    "memory": 0,
                    "offset": offset,
                    "size": size,
                    "digest": digest,
                }))
            }
            1 => {
                let (size, digest) = self.byte_vector()?;
                Ok(json!({
                    "mode": "passive",
                    "size": size,
                    "digest": digest,
                }))
            }
            2 => {
                let memory = self.uleb()?;
                let offset = self.const_expr()?;
                let (size, digest) = self.byte_vector()?;
                Ok(json!({
                    "mode": "active",
                    "memory": memory,
                    "offset": offset,
                    "size": size,
                    "digest": digest,
                }))
            }
            other => Err(format!("unsupported WebAssembly data segment mode {other}")),
        }
    }

    fn byte_vector(&mut self) -> Result<(usize, String), String> {
        let length = self.uleb()? as usize;
        let bytes = self.bytes(length)?;
        Ok((length, format!("{:016x}", fnv1a64(bytes))))
    }

    fn element_segment(&mut self) -> Result<Value, String> {
        let flags = self.uleb()?;
        match flags {
            0 => {
                let offset = self.const_expr()?;
                let items = self.func_indices()?;
                Ok(json!({
                    "mode": "active",
                    "table": 0,
                    "element": "funcref",
                    "offset": offset,
                    "items": items,
                }))
            }
            1 => {
                self.elemkind()?;
                let items = self.func_indices()?;
                Ok(json!({
                    "mode": "passive",
                    "element": "funcref",
                    "items": items,
                }))
            }
            2 => {
                let table = self.uleb()?;
                let offset = self.const_expr()?;
                self.elemkind()?;
                let items = self.func_indices()?;
                Ok(json!({
                    "mode": "active",
                    "table": table,
                    "element": "funcref",
                    "offset": offset,
                    "items": items,
                }))
            }
            3 => {
                self.elemkind()?;
                let items = self.func_indices()?;
                Ok(json!({
                    "mode": "declarative",
                    "element": "funcref",
                    "items": items,
                }))
            }
            4 => {
                let offset = self.const_expr()?;
                let items = self.expr_indices()?;
                Ok(json!({
                    "mode": "active",
                    "table": 0,
                    "element": "funcref",
                    "offset": offset,
                    "items": items,
                }))
            }
            5 => {
                let element = self.reftype()?;
                let items = self.expr_indices()?;
                Ok(json!({
                    "mode": "passive",
                    "element": element,
                    "items": items,
                }))
            }
            6 => {
                let table = self.uleb()?;
                let offset = self.const_expr()?;
                let element = self.reftype()?;
                let items = self.expr_indices()?;
                Ok(json!({
                    "mode": "active",
                    "table": table,
                    "element": element,
                    "offset": offset,
                    "items": items,
                }))
            }
            7 => {
                let element = self.reftype()?;
                let items = self.expr_indices()?;
                Ok(json!({
                    "mode": "declarative",
                    "element": element,
                    "items": items,
                }))
            }
            other => Err(format!(
                "unsupported WebAssembly element segment flags {other}"
            )),
        }
    }

    fn elemkind(&mut self) -> Result<(), String> {
        let kind = self.u8()?;
        if kind != 0 {
            return Err(format!("unsupported WebAssembly element kind {kind:#x}"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/wasm.rs"]
mod tests;
