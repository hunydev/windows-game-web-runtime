use crate::{PeError, Result, normalize_path};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct AssetHash {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PeReport {
    pub source_path: String,
    pub file_size: usize,
    pub sha256: String,
    pub dos: DosHeader,
    pub coff: CoffHeader,
    pub optional: OptionalHeader32,
    pub data_directories: Vec<DataDirectory>,
    pub sections: Vec<Section>,
    pub imports: Vec<ImportDll>,
    pub relocations: Vec<RelocationBlock>,
    pub summary: PeSummary,
}

#[derive(Debug, Clone, Serialize)]
pub struct DosHeader {
    pub e_lfanew: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoffHeader {
    pub machine: String,
    pub machine_raw: u16,
    pub number_of_sections: u16,
    pub time_date_stamp: u32,
    pub size_of_optional_header: u16,
    pub characteristics: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct OptionalHeader32 {
    pub magic: String,
    pub magic_raw: u16,
    pub address_of_entry_point_rva: u32,
    pub address_of_entry_point_va: u32,
    pub image_base: u32,
    pub section_alignment: u32,
    pub file_alignment: u32,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub subsystem: String,
    pub subsystem_raw: u16,
    pub dll_characteristics: u16,
    pub number_of_rva_and_sizes: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct DataDirectory {
    pub index: usize,
    pub name: String,
    pub rva: u32,
    pub size: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Section {
    pub name: String,
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_data_ptr: u32,
    pub raw_data_size: u32,
    pub characteristics: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportDll {
    pub dll: String,
    pub descriptor_rva: u32,
    pub original_first_thunk_rva: u32,
    pub first_thunk_rva: u32,
    pub functions: Vec<ImportFunction>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportFunction {
    pub name: Option<String>,
    pub ordinal: Option<u16>,
    pub hint: Option<u16>,
    pub lookup_thunk_rva: u32,
    pub iat_rva: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct RelocationBlock {
    pub page_rva: u32,
    pub block_size: u32,
    pub entries: Vec<RelocationEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RelocationEntry {
    pub kind: u8,
    pub kind_name: String,
    pub offset: u16,
    pub rva: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PeSummary {
    pub import_dll_count: usize,
    pub import_function_count: usize,
    pub relocation_block_count: usize,
    pub relocation_entry_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub source_path: String,
    pub imported_dll_count: usize,
    pub imported_function_count: usize,
    pub dlls: Vec<ImportDll>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OutputManifest {
    pub pe_layout_json: String,
    pub imports_json: String,
    pub baseline_md: String,
    pub m2_instruction_candidates_md: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeImageCopyRange {
    pub raw_start: usize,
    pub dst_start: usize,
    pub len: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportStubPlan {
    pub dll: String,
    pub name: String,
    pub ordinal: Option<u16>,
    pub iat_rva: u32,
    pub iat_va: u32,
    pub stub_va: u32,
}

pub fn parse_pe_file(path: &Path) -> Result<PeReport> {
    let bytes = fs::read(path)?;
    parse_pe_bytes(path, &bytes)
}

pub fn parse_pe_bytes(path: &Path, bytes: &[u8]) -> Result<PeReport> {
    if bytes.len() < 0x40 {
        return Err(PeError::Format("file is too small for an MZ header".into()));
    }
    if &bytes[0..2] != b"MZ" {
        return Err(PeError::Format("missing MZ signature".into()));
    }

    let e_lfanew = read_u32(bytes, 0x3c)?;
    let pe = e_lfanew as usize;
    if pe + 24 > bytes.len() || &bytes[pe..pe + 4] != b"PE\0\0" {
        return Err(PeError::Format("missing PE signature".into()));
    }

    let coff_off = pe + 4;
    let machine_raw = read_u16(bytes, coff_off)?;
    let number_of_sections = read_u16(bytes, coff_off + 2)?;
    let time_date_stamp = read_u32(bytes, coff_off + 4)?;
    let size_of_optional_header = read_u16(bytes, coff_off + 16)?;
    let characteristics = read_u16(bytes, coff_off + 18)?;

    let opt = coff_off + 20;
    let opt_size = size_of_optional_header as usize;
    if opt + opt_size > bytes.len() {
        return Err(PeError::Format("optional header extends past EOF".into()));
    }
    let magic_raw = read_u16(bytes, opt)?;
    if magic_raw != 0x10b {
        return Err(PeError::Format(format!(
            "expected PE32 optional header magic 0x10B, got 0x{magic_raw:04X}"
        )));
    }

    let address_of_entry_point_rva = read_u32(bytes, opt + 16)?;
    let image_base = read_u32(bytes, opt + 28)?;
    let section_alignment = read_u32(bytes, opt + 32)?;
    let file_alignment = read_u32(bytes, opt + 36)?;
    let size_of_image = read_u32(bytes, opt + 56)?;
    let size_of_headers = read_u32(bytes, opt + 60)?;
    let subsystem_raw = read_u16(bytes, opt + 68)?;
    let dll_characteristics = read_u16(bytes, opt + 70)?;
    let number_of_rva_and_sizes = read_u32(bytes, opt + 92)?;

    let mut data_directories = Vec::new();
    let dir_base = opt + 96;
    let dir_count = number_of_rva_and_sizes.min(16) as usize;
    for index in 0..dir_count {
        let off = dir_base + index * 8;
        if off + 8 > opt + opt_size {
            break;
        }
        data_directories.push(DataDirectory {
            index,
            name: data_directory_name(index).to_string(),
            rva: read_u32(bytes, off)?,
            size: read_u32(bytes, off + 4)?,
        });
    }

    let sec_base = opt + opt_size;
    let mut sections = Vec::new();
    for i in 0..number_of_sections as usize {
        let off = sec_base + i * 40;
        if off + 40 > bytes.len() {
            return Err(PeError::Format("section table extends past EOF".into()));
        }
        let name = section_name(&bytes[off..off + 8]);
        sections.push(Section {
            name,
            virtual_size: read_u32(bytes, off + 8)?,
            virtual_address: read_u32(bytes, off + 12)?,
            raw_data_size: read_u32(bytes, off + 16)?,
            raw_data_ptr: read_u32(bytes, off + 20)?,
            characteristics: read_u32(bytes, off + 36)?,
        });
    }

    let imports = parse_imports(bytes, &sections, directory(&data_directories, 1))?;
    let relocations = parse_relocations(bytes, &sections, directory(&data_directories, 5))?;
    let summary = PeSummary {
        import_dll_count: imports.len(),
        import_function_count: imports.iter().map(|dll| dll.functions.len()).sum(),
        relocation_block_count: relocations.len(),
        relocation_entry_count: relocations.iter().map(|block| block.entries.len()).sum(),
    };

    Ok(PeReport {
        source_path: normalize_path(path),
        file_size: bytes.len(),
        sha256: sha256_hex(bytes),
        dos: DosHeader { e_lfanew },
        coff: CoffHeader {
            machine: machine_name(machine_raw).to_string(),
            machine_raw,
            number_of_sections,
            time_date_stamp,
            size_of_optional_header,
            characteristics,
        },
        optional: OptionalHeader32 {
            magic: "PE32".to_string(),
            magic_raw,
            address_of_entry_point_rva,
            address_of_entry_point_va: image_base.wrapping_add(address_of_entry_point_rva),
            image_base,
            section_alignment,
            file_alignment,
            size_of_image,
            size_of_headers,
            subsystem: subsystem_name(subsystem_raw).to_string(),
            subsystem_raw,
            dll_characteristics,
            number_of_rva_and_sizes,
        },
        data_directories,
        sections,
        imports,
        relocations,
        summary,
    })
}

pub fn pe_header_copy_len(size_of_headers: u32, file_len: usize, image_len: usize) -> usize {
    (size_of_headers as usize).min(file_len).min(image_len)
}

pub fn pe_section_copy_ranges(
    sections: &[Section],
    file_len: usize,
    image_len: usize,
) -> Vec<PeImageCopyRange> {
    let mut ranges = Vec::new();
    for section in sections {
        let raw_start = section.raw_data_ptr as usize;
        if raw_start >= file_len {
            continue;
        }
        let raw_end = raw_start
            .saturating_add(section.raw_data_size as usize)
            .min(file_len);
        let dst_start = section.virtual_address as usize;
        if dst_start >= image_len {
            continue;
        }
        let dst_end = dst_start.saturating_add(raw_end - raw_start).min(image_len);
        ranges.push(PeImageCopyRange {
            raw_start,
            dst_start,
            len: dst_end - dst_start,
        });
    }
    ranges
}

pub fn plan_import_stubs(
    imports: &[ImportDll],
    image_base: u32,
    first_stub_va: u32,
    stub_stride: u32,
) -> Vec<ImportStubPlan> {
    let mut stub_va = first_stub_va;
    let mut plans = Vec::new();
    for dll in imports {
        for function in &dll.functions {
            plans.push(ImportStubPlan {
                dll: dll.dll.clone(),
                name: function
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("ordinal_{}", function.ordinal.unwrap_or_default())),
                ordinal: function.ordinal,
                iat_rva: function.iat_rva,
                iat_va: image_base.wrapping_add(function.iat_rva),
                stub_va,
            });
            stub_va = stub_va.wrapping_add(stub_stride);
        }
    }
    plans
}

pub fn asset_hash(path: &Path) -> Result<AssetHash> {
    let (size, digest) = if path.is_dir() {
        hash_directory(path)?
    } else {
        let bytes = fs::read(path)?;
        (bytes.len() as u64, sha256_hex(&bytes))
    };
    Ok(AssetHash {
        path: normalize_path(path),
        size,
        sha256: digest,
    })
}

pub fn write_milestone_outputs(
    report: &PeReport,
    asset_paths: &[PathBuf],
    out_dir: &Path,
) -> Result<OutputManifest> {
    fs::create_dir_all(out_dir)?;

    let pe_layout_path = out_dir.join("pe-layout.json");
    let imports_path = out_dir.join("imports.json");
    let baseline_path = out_dir.join("baseline.md");
    let m2_path = out_dir.join("m2-instruction-candidates.md");

    let imports = ImportReport {
        source_path: report.source_path.clone(),
        imported_dll_count: report.summary.import_dll_count,
        imported_function_count: report.summary.import_function_count,
        dlls: report.imports.clone(),
    };

    write_json(&pe_layout_path, report)?;
    write_json(&imports_path, &imports)?;

    let mut hashes = Vec::new();
    hashes.push(AssetHash {
        path: report.source_path.clone(),
        size: report.file_size as u64,
        sha256: report.sha256.clone(),
    });
    for path in asset_paths {
        hashes.push(asset_hash(path)?);
    }

    fs::write(&baseline_path, baseline_markdown(report, &hashes))?;
    fs::write(&m2_path, m2_instruction_candidates_markdown(report))?;

    Ok(OutputManifest {
        pe_layout_json: normalize_path(&pe_layout_path),
        imports_json: normalize_path(&imports_path),
        baseline_md: normalize_path(&baseline_path),
        m2_instruction_candidates_md: normalize_path(&m2_path),
    })
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut file = fs::File::create(path)?;
    serde_json::to_writer_pretty(&mut file, value)
        .map_err(|err| PeError::Format(format!("json serialization failed: {err}")))?;
    file.write_all(b"\n")?;
    Ok(())
}

fn parse_imports(
    bytes: &[u8],
    sections: &[Section],
    dir: Option<&DataDirectory>,
) -> Result<Vec<ImportDll>> {
    let Some(dir) = dir else {
        return Ok(Vec::new());
    };
    if dir.rva == 0 || dir.size == 0 {
        return Ok(Vec::new());
    }
    let mut imports = Vec::new();
    let mut desc_rva = dir.rva;
    loop {
        let desc_off = rva_to_offset(sections, desc_rva, bytes.len())?;
        let original_first_thunk = read_u32(bytes, desc_off)?;
        let time_date_stamp = read_u32(bytes, desc_off + 4)?;
        let forwarder_chain = read_u32(bytes, desc_off + 8)?;
        let name_rva = read_u32(bytes, desc_off + 12)?;
        let first_thunk = read_u32(bytes, desc_off + 16)?;

        if original_first_thunk == 0
            && time_date_stamp == 0
            && forwarder_chain == 0
            && name_rva == 0
            && first_thunk == 0
        {
            break;
        }

        let dll = read_c_string(bytes, rva_to_offset(sections, name_rva, bytes.len())?)?;
        let lookup_rva = if original_first_thunk != 0 {
            original_first_thunk
        } else {
            first_thunk
        };
        let mut functions = Vec::new();
        let mut index = 0u32;
        loop {
            let lookup_entry_rva = lookup_rva + index * 4;
            let lookup_off = rva_to_offset(sections, lookup_entry_rva, bytes.len())?;
            let thunk = read_u32(bytes, lookup_off)?;
            if thunk == 0 {
                break;
            }

            let iat_rva = first_thunk + index * 4;
            let function = if thunk & 0x8000_0000 != 0 {
                ImportFunction {
                    name: None,
                    ordinal: Some((thunk & 0xffff) as u16),
                    hint: None,
                    lookup_thunk_rva: lookup_entry_rva,
                    iat_rva,
                }
            } else {
                let hint_name_off = rva_to_offset(sections, thunk, bytes.len())?;
                let hint = read_u16(bytes, hint_name_off)?;
                let name = read_c_string(bytes, hint_name_off + 2)?;
                ImportFunction {
                    name: Some(name),
                    ordinal: None,
                    hint: Some(hint),
                    lookup_thunk_rva: lookup_entry_rva,
                    iat_rva,
                }
            };
            functions.push(function);
            index += 1;
        }

        imports.push(ImportDll {
            dll,
            descriptor_rva: desc_rva,
            original_first_thunk_rva: original_first_thunk,
            first_thunk_rva: first_thunk,
            functions,
        });
        desc_rva += 20;
    }
    Ok(imports)
}

fn parse_relocations(
    bytes: &[u8],
    sections: &[Section],
    dir: Option<&DataDirectory>,
) -> Result<Vec<RelocationBlock>> {
    let Some(dir) = dir else {
        return Ok(Vec::new());
    };
    if dir.rva == 0 || dir.size == 0 {
        return Ok(Vec::new());
    }

    let mut blocks = Vec::new();
    let mut consumed = 0u32;
    while consumed + 8 <= dir.size {
        let block_rva = dir.rva + consumed;
        let block_off = rva_to_offset(sections, block_rva, bytes.len())?;
        let page_rva = read_u32(bytes, block_off)?;
        let block_size = read_u32(bytes, block_off + 4)?;
        if page_rva == 0 || block_size < 8 {
            break;
        }
        if consumed + block_size > dir.size {
            return Err(PeError::Format(
                "relocation block exceeds relocation directory".into(),
            ));
        }

        let count = (block_size - 8) / 2;
        let mut entries = Vec::new();
        for i in 0..count as usize {
            let raw = read_u16(bytes, block_off + 8 + i * 2)?;
            let kind = (raw >> 12) as u8;
            let offset = raw & 0x0fff;
            entries.push(RelocationEntry {
                kind,
                kind_name: relocation_kind_name(kind).to_string(),
                offset,
                rva: page_rva + offset as u32,
            });
        }
        blocks.push(RelocationBlock {
            page_rva,
            block_size,
            entries,
        });
        consumed += block_size;
    }
    Ok(blocks)
}

fn baseline_markdown(report: &PeReport, hashes: &[AssetHash]) -> String {
    let mut lines = vec![
        "# program Web Runtime Baseline".to_string(),
        String::new(),
        "Generated from the patched local game files. Game executable and data files are treated as read-only milestone inputs.".to_string(),
        String::new(),
        "## Input Hashes".to_string(),
        String::new(),
        "| Path | Size | SHA256 |".to_string(),
        "| --- | ---: | --- |".to_string(),
    ];
    for hash in hashes {
        lines.push(format!(
            "| `{}` | {} | `{}` |",
            hash.path, hash.size, hash.sha256
        ));
    }
    lines.push(String::new());
    lines.push("## PE Summary".to_string());
    lines.push(String::new());
    lines.push(format!(
        "- Machine: `{}` (`0x{:04X}`)",
        report.coff.machine, report.coff.machine_raw
    ));
    lines.push(format!(
        "- Image base: `0x{:08X}`",
        report.optional.image_base
    ));
    lines.push(format!(
        "- Entry point: RVA `0x{:08X}`, VA `0x{:08X}`",
        report.optional.address_of_entry_point_rva, report.optional.address_of_entry_point_va
    ));
    lines.push(format!("- Subsystem: `{}`", report.optional.subsystem));
    lines.push(format!("- Sections: {}", report.sections.len()));
    lines.push(format!(
        "- Imports: {} DLLs, {} functions",
        report.summary.import_dll_count, report.summary.import_function_count
    ));
    lines.push(format!(
        "- Relocations: {} blocks, {} entries",
        report.summary.relocation_block_count, report.summary.relocation_entry_count
    ));
    lines.push(String::new());
    lines.push("## Sections".to_string());
    lines.push(String::new());
    lines.push("| Name | VA | Virtual Size | Raw Ptr | Raw Size | Characteristics |".to_string());
    lines.push("| --- | ---: | ---: | ---: | ---: | ---: |".to_string());
    for section in &report.sections {
        lines.push(format!(
            "| `{}` | `0x{:08X}` | `0x{:X}` | `0x{:X}` | `0x{:X}` | `0x{:08X}` |",
            section.name,
            section.virtual_address,
            section.virtual_size,
            section.raw_data_ptr,
            section.raw_data_size,
            section.characteristics
        ));
    }
    lines.push(String::new());
    lines.push("## Imported DLLs".to_string());
    lines.push(String::new());
    for dll in &report.imports {
        lines.push(format!("- `{}`: {} imports", dll.dll, dll.functions.len()));
    }
    lines.push(String::new());
    lines.push("## M0-M1 Completion Notes".to_string());
    lines.push(String::new());
    lines.push("- `pe-layout.json` contains PE headers, sections, data directories, imports, and base relocations.".to_string());
    lines.push(
        "- `imports.json` contains a focused import table for Win32/DirectX shim planning."
            .to_string(),
    );
    lines.push("- `m2-instruction-candidates.md` lists the first interpreter opcode families to implement next.".to_string());
    lines.push(String::new());
    lines.join("\n")
}

fn m2_instruction_candidates_markdown(report: &PeReport) -> String {
    let mut dll_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for dll in &report.imports {
        let names = dll
            .functions
            .iter()
            .map(|f| {
                f.name
                    .clone()
                    .unwrap_or_else(|| format!("ordinal_{}", f.ordinal.unwrap_or_default()))
            })
            .collect::<Vec<_>>();
        dll_map.insert(dll.dll.clone(), names);
    }

    let mut lines = Vec::new();
    lines.push("# M2 x86 Instruction Candidates".to_string());
    lines.push(String::new());
    lines.push("This is the seed list for the M2 interpreter. It is intentionally conservative: implement the smallest interpreter that can move from the PE entry point to the first Win32 import thunk, then expand from trace failures.".to_string());
    lines.push(String::new());
    lines.push("## Entry Point".to_string());
    lines.push(String::new());
    lines.push(format!(
        "- RVA: `0x{:08X}`",
        report.optional.address_of_entry_point_rva
    ));
    lines.push(format!(
        "- VA: `0x{:08X}`",
        report.optional.address_of_entry_point_va
    ));
    lines.push(String::new());
    lines.push("## First Opcode Families".to_string());
    lines.push(String::new());
    lines.push("- Data movement: `mov`, `lea`, `push`, `pop`, `xchg`".to_string());
    lines.push(
        "- Arithmetic: `add`, `sub`, `inc`, `dec`, `imul`, `mul`, `div`, `idiv`, `neg`".to_string(),
    );
    lines.push("- Logic/flags: `and`, `or`, `xor`, `not`, `test`, `cmp`".to_string());
    lines.push("- Control flow: `call`, `ret`, `jmp`, `jcc`, `loop`".to_string());
    lines.push("- Stack/frame: `push ebp`, `mov ebp, esp`, `leave`, `retn imm16`".to_string());
    lines.push("- Bit/shift: `shl`, `shr`, `sar`, `rol`, `ror`".to_string());
    lines.push(
        "- String ops: `rep movs*`, `rep stos*`, `lods*`, `scas*` when encountered by trace"
            .to_string(),
    );
    lines.push("- Sign/zero extension: `movsx`, `movzx`, `cbw/cwde`, `cwd/cdq`".to_string());
    lines.push(
        "- FPU: defer until a trace reaches an FPU opcode; keep a trap with opcode bytes and EIP."
            .to_string(),
    );
    lines.push(String::new());
    lines.push("## Required Import Thunk Targets".to_string());
    lines.push(String::new());
    for (dll, names) in dll_map {
        lines.push(format!("### `{dll}`"));
        lines.push(String::new());
        for name in names {
            lines.push(format!("- `{name}`"));
        }
        lines.push(String::new());
    }
    lines.push("## M2 Completion Target".to_string());
    lines.push(String::new());
    lines.push("- CPU state can execute from entry point.".to_string());
    lines.push("- Stack changes are traced.".to_string());
    lines.push(
        "- The first import thunk call is detected and logged with DLL/API identity.".to_string(),
    );
    lines.push(
        "- Unsupported opcodes fail with EIP, opcode bytes, and register snapshot.".to_string(),
    );
    lines.push(String::new());
    lines.join("\n")
}

fn directory(dirs: &[DataDirectory], index: usize) -> Option<&DataDirectory> {
    dirs.iter().find(|dir| dir.index == index)
}

fn rva_to_offset(sections: &[Section], rva: u32, file_len: usize) -> Result<usize> {
    for section in sections {
        let start = section.virtual_address;
        let span = section.virtual_size.max(section.raw_data_size);
        let end = start.saturating_add(span);
        if rva >= start && rva < end {
            let offset = section.raw_data_ptr.saturating_add(rva - start) as usize;
            if offset < file_len {
                return Ok(offset);
            }
        }
    }
    let offset = rva as usize;
    if offset < file_len {
        Ok(offset)
    } else {
        Err(PeError::Format(format!(
            "RVA 0x{rva:08X} is not mapped to a file offset"
        )))
    }
}

fn read_u16(bytes: &[u8], off: usize) -> Result<u16> {
    let raw = bytes
        .get(off..off + 2)
        .ok_or_else(|| PeError::Format(format!("read_u16 out of range at 0x{off:X}")))?;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}

fn read_u32(bytes: &[u8], off: usize) -> Result<u32> {
    let raw = bytes
        .get(off..off + 4)
        .ok_or_else(|| PeError::Format(format!("read_u32 out of range at 0x{off:X}")))?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn read_c_string(bytes: &[u8], off: usize) -> Result<String> {
    if off >= bytes.len() {
        return Err(PeError::Format(format!(
            "string offset out of range at 0x{off:X}"
        )));
    }
    let end = bytes[off..]
        .iter()
        .position(|&b| b == 0)
        .map(|pos| off + pos)
        .ok_or_else(|| PeError::Format(format!("unterminated string at 0x{off:X}")))?;
    Ok(String::from_utf8_lossy(&bytes[off..end]).to_string())
}

fn section_name(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).to_string()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_directory(path: &Path) -> Result<(u64, String)> {
    let mut files = Vec::new();
    collect_files(path, &mut files)?;
    files.sort();

    let mut total_size = 0u64;
    let mut hasher = Sha256::new();
    for file in files {
        let rel = file.strip_prefix(path).unwrap_or(&file);
        let rel_string = normalize_path(rel);
        let bytes = fs::read(&file)?;
        total_size += bytes.len() as u64;
        hasher.update(rel_string.as_bytes());
        hasher.update([0]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update([0]);
        hasher.update(&bytes);
    }

    let digest = hasher.finalize();
    Ok((
        total_size,
        digest.iter().map(|b| format!("{b:02x}")).collect(),
    ))
}

fn collect_files(path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        if child.is_dir() {
            collect_files(&child, out)?;
        } else if child.is_file() {
            out.push(child);
        }
    }
    Ok(())
}

fn machine_name(machine: u16) -> &'static str {
    match machine {
        0x014c => "IMAGE_FILE_MACHINE_I386",
        0x8664 => "IMAGE_FILE_MACHINE_AMD64",
        0xaa64 => "IMAGE_FILE_MACHINE_ARM64",
        _ => "UNKNOWN",
    }
}

fn subsystem_name(subsystem: u16) -> &'static str {
    match subsystem {
        2 => "Windows GUI",
        3 => "Windows CUI",
        _ => "UNKNOWN",
    }
}

fn data_directory_name(index: usize) -> &'static str {
    match index {
        0 => "Export Table",
        1 => "Import Table",
        2 => "Resource Table",
        3 => "Exception Table",
        4 => "Certificate Table",
        5 => "Base Relocation Table",
        6 => "Debug",
        7 => "Architecture",
        8 => "Global Ptr",
        9 => "TLS Table",
        10 => "Load Config Table",
        11 => "Bound Import",
        12 => "IAT",
        13 => "Delay Import Descriptor",
        14 => "CLR Runtime Header",
        15 => "Reserved",
        _ => "Unknown",
    }
}

fn relocation_kind_name(kind: u8) -> &'static str {
    match kind {
        0 => "ABSOLUTE",
        1 => "HIGH",
        2 => "LOW",
        3 => "HIGHLOW",
        4 => "HIGHADJ",
        10 => "DIR64",
        _ => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pe_image_copy_helpers_clamp_to_file_and_image_bounds() {
        assert_eq!(pe_header_copy_len(0x400, 0x300, 0x200), 0x200);

        let sections = vec![
            Section {
                name: ".text".to_string(),
                virtual_address: 0x100,
                virtual_size: 0x80,
                raw_data_ptr: 0x20,
                raw_data_size: 0x100,
                characteristics: 0,
            },
            Section {
                name: ".skip-file".to_string(),
                virtual_address: 0x180,
                virtual_size: 0x40,
                raw_data_ptr: 0x300,
                raw_data_size: 0x80,
                characteristics: 0,
            },
            Section {
                name: ".skip-image".to_string(),
                virtual_address: 0x300,
                virtual_size: 0x40,
                raw_data_ptr: 0x10,
                raw_data_size: 0x20,
                characteristics: 0,
            },
        ];

        assert_eq!(
            pe_section_copy_ranges(&sections, 0x100, 0x180),
            vec![PeImageCopyRange {
                raw_start: 0x20,
                dst_start: 0x100,
                len: 0x80,
            }]
        );
    }

    #[test]
    fn import_stub_plans_preserve_import_order_and_ordinal_names() {
        let imports = vec![ImportDll {
            dll: "KERNEL32.dll".to_string(),
            descriptor_rva: 0,
            original_first_thunk_rva: 0,
            first_thunk_rva: 0x2000,
            functions: vec![
                ImportFunction {
                    name: Some("LoadLibraryA".to_string()),
                    ordinal: None,
                    hint: Some(1),
                    lookup_thunk_rva: 0x1000,
                    iat_rva: 0x2000,
                },
                ImportFunction {
                    name: None,
                    ordinal: Some(7),
                    hint: None,
                    lookup_thunk_rva: 0x1004,
                    iat_rva: 0x2004,
                },
            ],
        }];

        let plans = plan_import_stubs(&imports, 0x0040_0000, 0x7000_0000, 0x10);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].name, "LoadLibraryA");
        assert_eq!(plans[0].iat_va, 0x0040_2000);
        assert_eq!(plans[0].stub_va, 0x7000_0000);
        assert_eq!(plans[1].name, "ordinal_7");
        assert_eq!(plans[1].ordinal, Some(7));
        assert_eq!(plans[1].iat_va, 0x0040_2004);
        assert_eq!(plans[1].stub_va, 0x7000_0010);
    }
}
