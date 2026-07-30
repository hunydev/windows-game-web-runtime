use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

mod audio;
pub mod cpu;
mod debug_snapshot;
pub mod diagnostics;
mod input;
mod memory;
pub mod pe;
mod recovery;
mod render;
mod save;
mod wasm_api;
mod win32;

pub use cpu::CpuState;
pub use input::{VirtualKey, parse_virtual_key_name};
pub use pe::*;
pub use wasm_api::*;

use audio::{
    MIDI_STREAM_BLOCK_PAYLOAD_SIZE, MidiHeaderMemoryReader, MidiSinkEvent, MidiStreamCompletion,
    MidiStreamHeaderTiming, SoundFormat, SoundPlaybackAdvance, VirtualMidiStream,
    VirtualSoundBuffer, midi_stream_event_type, midi_stream_tempo_value,
    plan_midi_stream_block_allocation, read_midi_stream_header_events,
    scheduled_midi_stream_events,
};
use cpu::{
    FLAG_CF, FLAG_DF, FLAG_OF, FLAG_PF, FLAG_SF, FLAG_ZF, Reg32, format_registers, reg8_name,
    reg16_name,
};
use memory::VirtualMemory;
use render::{
    FastSpriteBltContext, FastSpriteBltInfo, PaletteEntry, SignedRect, SurfaceColorKey,
    SurfaceRect, TextRemovalMode, VirtualDc, VirtualFont, VirtualPalette, VirtualSurface,
    VirtualTextDraw, bytes_per_pixel_for_bpp, default_palette_entries, effective_palette_entry,
    hash_bytes_hex, hash_palette_entries, palette_rgba_lookup, system_palette_entries,
};
use save::{VirtualFile, canonical_virtual_file_path};
use win32::{api_arg_count, is_cdecl_api};

pub type Result<T> = std::result::Result<T, PeError>;
type FldResourceLookup = Option<(String, Vec<u8>, u32, u32)>;

const SCRATCH_BASE: u32 = 0x1000_0000;
const SCRATCH_SIZE: u32 = 0x0400_0000;
const RECENT_API_CALL_DEBUG_LIMIT: usize = 4096;
const RECENT_AUDIO_API_CALL_DEBUG_LIMIT: usize = 1024;
const API_CALL_RETAIN_LIMIT: usize = 4096;
const API_CALL_DRAIN_BATCH: usize = 512;
const FAST_SPRITE_BLT_API_LOG_LIMIT: u32 = 32;
const CPU_STEPS_PER_VIRTUAL_MS: usize = 6_000;
const CPU_CLOCK_ACCOUNTING_BATCH: usize = 1024;
const PRIMARY_DIRTY_FRAME_COALESCE_STEPS: usize = 112_000;
const FRAME_ADVANCE_NONE: u8 = 0;
const FRAME_ADVANCE_FLIP: u8 = 1;
const FRAME_ADVANCE_PRIMARY_DIRTY: u8 = 2;
const FRAME_ADVANCE_MEMORY_DIRTY: u8 = 3;
const FIELD_VIEW_X_VA: u32 = 0x0045_76DC;
const FIELD_VIEW_Y_VA: u32 = 0x0045_76DE;
const FIELD_MAP_WIDTH_VA: u32 = 0x0059_5ADA;
const FIELD_MAP_HEIGHT_VA: u32 = 0x0059_5ADC;
const FIELD_CAMERA_MOVE_DIRECTION_VA: u32 = 0x0057_4532;
const SELECTED_ROOT_VA: u32 = 0x0059_DE30;
const SELECTED_ROOT_EXECUTOR_FUNCTION_VA: u32 = 0x0040_ADC9;
const FIELD_OBJECT_DIRECTION_OFFSET: u32 = 0x68;
const FIELD_OBJECT_WIDTH_TILES_OFFSET: u32 = 0xE6;
const FIELD_OBJECT_HEIGHT_TILES_OFFSET: u32 = 0xE7;
const FIELD_OBJECT_TILE_X_OFFSET: u32 = 0xE8;
const FIELD_OBJECT_TILE_Y_OFFSET: u32 = 0xEA;

#[derive(Debug)]
pub enum PeError {
    Io(io::Error),
    Format(String),
}

impl fmt::Display for PeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PeError::Io(err) => write!(f, "{err}"),
            PeError::Format(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for PeError {}

impl From<io::Error> for PeError {
    fn from(value: io::Error) -> Self {
        PeError::Io(value)
    }
}

#[derive(Debug, Clone)]
pub struct LoadedImage {
    pub source_path: String,
    asset_root: PathBuf,
    assets: BTreeMap<String, Vec<u8>>,
    pub image_base: u32,
    pub entry_point_va: u32,
    pub size_of_image: u32,
    memory: VirtualMemory,
    import_thunks_by_iat: BTreeMap<u32, ImportThunk>,
    import_thunks_by_stub: BTreeMap<u32, ImportThunk>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportThunk {
    pub dll: String,
    pub name: String,
    pub ordinal: Option<u16>,
    pub iat_rva: u32,
    pub iat_va: u32,
    pub stub_va: u32,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct TraceInputEvent {
    pub step: usize,
    pub key: VirtualKey,
    pub down: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TraceOptions {
    pub max_steps: usize,
    pub start_va: Option<u32>,
    pub continue_after_imports: bool,
    pub break_on_api: Option<String>,
    pub held_keys: Vec<VirtualKey>,
    pub input_events: Vec<TraceInputEvent>,
    pub record_events: bool,
    pub record_api_calls: bool,
}

impl Default for TraceOptions {
    fn default() -> Self {
        Self {
            max_steps: 256,
            start_va: None,
            continue_after_imports: false,
            break_on_api: None,
            held_keys: Vec::new(),
            input_events: Vec::new(),
            record_events: true,
            record_api_calls: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TraceOutcome {
    pub source_path: String,
    pub entry_point_va: u32,
    pub start_va: u32,
    pub max_steps: usize,
    pub step_count: usize,
    pub events: Vec<TraceEvent>,
    pub api_calls: Vec<ApiCallEvent>,
    pub display_frame: Option<FrameSnapshot>,
    pub debug_snapshot: DebugSnapshot,
    pub result: TraceResult,
}

#[derive(Debug, Clone, Serialize)]
pub enum RuntimeStopReason {
    StepBudget,
    FrameAdvanced {
        source: u8,
    },
    MessageWait {
        step: usize,
        eip: u32,
        tick_count: u32,
    },
    ImportThunk {
        step: usize,
        eip: u32,
        return_va: u32,
        thunk: ImportThunk,
    },
    UnsupportedOpcode(UnsupportedOpcode),
    UnsupportedApi(UnsupportedApi),
}

#[derive(Debug, Clone, Serialize)]
pub enum TraceResult {
    ImportThunk {
        step: usize,
        eip: u32,
        return_va: u32,
        thunk: ImportThunk,
    },
    UnsupportedOpcode(UnsupportedOpcode),
    UnsupportedApi(UnsupportedApi),
    StepLimit {
        eip: u32,
        registers: CpuState,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct TraceEvent {
    pub step: usize,
    pub eip: u32,
    pub bytes: String,
    pub instruction: String,
    pub registers_before: CpuState,
    pub stack: Option<StackEffect>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StackEffect {
    pub action: String,
    pub value: u32,
    pub esp_before: u32,
    pub esp_after: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnsupportedOpcode {
    pub step: usize,
    pub eip: u32,
    pub bytes: String,
    pub reason: String,
    pub registers: CpuState,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnsupportedApi {
    pub step: usize,
    pub eip: u32,
    pub dll: String,
    pub name: String,
    pub registers: CpuState,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiCallEvent {
    pub frame_counter: u64,
    pub step: usize,
    pub eip: u32,
    pub dll: String,
    pub name: String,
    pub args: Vec<u32>,
    pub result: u32,
    pub stack_pop_bytes: u32,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeTraceExport {
    pub manifest: RuntimeTraceManifest,
    pub jsonl: String,
    pub events: Vec<RuntimeTraceEvent>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeTraceManifest {
    pub trace_id: String,
    pub game: String,
    pub profiles: Vec<String>,
    pub start_frame: u64,
    pub end_frame: u64,
    pub trigger: Option<String>,
    pub event_count: usize,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeTraceEvent {
    pub seq: u64,
    pub frame: u64,
    pub tick: u32,
    pub step: usize,
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_stream: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_stream: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_opcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_opcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dll: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    #[serde(rename = "surfaceHandle", skip_serializing_if = "Option::is_none")]
    pub surface_handle: Option<String>,
    #[serde(rename = "returnedHandle", skip_serializing_if = "Option::is_none")]
    pub returned_handle: Option<String>,
    #[serde(rename = "sourceLabel", skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(rename = "destinationLabel", skip_serializing_if = "Option::is_none")]
    pub destination_label: Option<String>,
    #[serde(rename = "sourceResourceName", skip_serializing_if = "Option::is_none")]
    pub source_resource_name: Option<String>,
    #[serde(
        rename = "destinationResourceName",
        skip_serializing_if = "Option::is_none"
    )]
    pub destination_resource_name: Option<String>,
    #[serde(rename = "sourceSurfaceSize", skip_serializing_if = "Option::is_none")]
    pub source_surface_size: Option<String>,
    #[serde(
        rename = "destinationSurfaceSize",
        skip_serializing_if = "Option::is_none"
    )]
    pub destination_surface_size: Option<String>,
    #[serde(rename = "resourceName", skip_serializing_if = "Option::is_none")]
    pub resource_name: Option<String>,
    #[serde(rename = "resourceType", skip_serializing_if = "Option::is_none")]
    pub resource_type: Option<String>,
    #[serde(rename = "resourceSlot", skip_serializing_if = "Option::is_none")]
    pub resource_slot: Option<String>,
    #[serde(rename = "archiveOffset", skip_serializing_if = "Option::is_none")]
    pub archive_offset: Option<String>,
    #[serde(rename = "imageWidth", skip_serializing_if = "Option::is_none")]
    pub image_width: Option<u32>,
    #[serde(rename = "imageHeight", skip_serializing_if = "Option::is_none")]
    pub image_height: Option<u32>,
    #[serde(rename = "colorKey", skip_serializing_if = "Option::is_none")]
    pub color_key: Option<String>,
    #[serde(rename = "pixelHash", skip_serializing_if = "Option::is_none")]
    pub pixel_hash: Option<String>,
    #[serde(rename = "paletteHash", skip_serializing_if = "Option::is_none")]
    pub palette_hash: Option<String>,
    #[serde(rename = "byteLength", skip_serializing_if = "Option::is_none")]
    pub byte_length: Option<usize>,
    #[serde(rename = "writeRect", skip_serializing_if = "Option::is_none")]
    pub write_rect: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub state: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

pub fn load_pe_image_file(path: &Path) -> Result<LoadedImage> {
    let bytes = fs::read(path)?;
    load_pe_image_bytes(path, &bytes)
}

pub fn load_pe_image_bytes(path: &Path, bytes: &[u8]) -> Result<LoadedImage> {
    let report = parse_pe_bytes(path, bytes)?;
    let mut image = LoadedImage {
        source_path: normalize_path(path),
        asset_root: path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        assets: BTreeMap::new(),
        image_base: report.optional.image_base,
        entry_point_va: report.optional.address_of_entry_point_va,
        size_of_image: report.optional.size_of_image,
        memory: VirtualMemory::new(
            report.optional.image_base,
            report.optional.size_of_image,
            0x0012_0000,
            0x0001_0000,
            SCRATCH_BASE,
            SCRATCH_SIZE,
        ),
        import_thunks_by_iat: BTreeMap::new(),
        import_thunks_by_stub: BTreeMap::new(),
    };

    let header_len = pe_header_copy_len(
        report.optional.size_of_headers,
        bytes.len(),
        image.memory.image_len(),
    );
    image.memory.image_mut()[..header_len].copy_from_slice(&bytes[..header_len]);

    for range in pe_section_copy_ranges(&report.sections, bytes.len(), image.memory.image_len()) {
        let dst_end = range.dst_start + range.len;
        image.memory.image_mut()[range.dst_start..dst_end]
            .copy_from_slice(&bytes[range.raw_start..range.raw_start + range.len]);
    }

    for plan in plan_import_stubs(
        &report.imports,
        report.optional.image_base,
        0x7000_0000,
        0x10,
    ) {
        let thunk = ImportThunk {
            dll: plan.dll,
            name: plan.name,
            ordinal: plan.ordinal,
            iat_rva: plan.iat_rva,
            iat_va: plan.iat_va,
            stub_va: plan.stub_va,
        };
        image.write_u32_va(thunk.iat_va, thunk.stub_va)?;
        image
            .import_thunks_by_iat
            .insert(thunk.iat_va, thunk.clone());
        image.import_thunks_by_stub.insert(thunk.stub_va, thunk);
    }

    Ok(image)
}

impl LoadedImage {
    pub fn insert_asset_bytes(&mut self, name: impl AsRef<str>, data: Vec<u8>) {
        self.assets.insert(Self::asset_key(name.as_ref()), data);
    }

    pub fn asset_count(&self) -> usize {
        self.assets.len()
    }

    pub fn import_by_iat_va(&self, iat_va: u32) -> Option<&ImportThunk> {
        self.import_thunks_by_iat.get(&iat_va)
    }

    pub fn import_by_stub_va(&self, stub_va: u32) -> Option<&ImportThunk> {
        self.import_thunks_by_stub.get(&stub_va)
    }

    fn memory_asset_bytes(&self, requested: &str) -> Option<(String, Vec<u8>)> {
        let key = Self::asset_key(requested);
        self.assets.get(&key).map(|bytes| (key, bytes.clone()))
    }

    fn asset_key(value: &str) -> String {
        let trimmed = value.trim().trim_matches('"');
        trimmed
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(trimmed)
            .to_ascii_lowercase()
    }

    fn read_u8_va(&self, va: u32) -> Result<u8> {
        self.memory.read_u8_va(va)
    }

    fn read_u32_va(&self, va: u32) -> Result<u32> {
        self.memory.read_u32_va(va)
    }

    fn read_u16_va(&self, va: u32) -> Result<u16> {
        self.memory.read_u16_va(va)
    }

    fn read_bytes_va(&self, va: u32, len: usize) -> Result<Vec<u8>> {
        self.memory.read_bytes_va(va, len)
    }

    fn read_slice_va(&self, va: u32, len: usize) -> Result<&[u8]> {
        self.memory.read_slice_va(va, len)
    }

    fn write_u8_va(&mut self, va: u32, value: u8) -> Result<()> {
        self.memory.write_u8_va(va, value)
    }

    fn write_bytes_va(&mut self, va: u32, bytes: &[u8]) -> Result<()> {
        self.memory.write_bytes_va(va, bytes)
    }

    fn read_c_string_va(&self, va: u32, max_len: usize) -> Result<String> {
        self.memory.read_c_string_va(va, max_len)
    }

    fn write_u32_va(&mut self, va: u32, value: u32) -> Result<()> {
        self.memory.write_u32_va(va, value)
    }

    fn stack_base(&self) -> u32 {
        self.memory.stack_base()
    }

    fn stack_size(&self) -> u32 {
        self.memory.stack_size()
    }

    fn scratch_base(&self) -> u32 {
        self.memory.scratch_base()
    }

    fn scratch_size(&self) -> u32 {
        self.memory.scratch_size()
    }
}

impl debug_snapshot::DebugMemoryReader for LoadedImage {
    fn read_u8(&self, va: u32) -> u8 {
        self.read_u8_va(va).unwrap_or(0)
    }

    fn read_u16(&self, va: u32) -> u16 {
        self.read_u16_va(va).unwrap_or(0)
    }

    fn read_u32(&self, va: u32) -> u32 {
        self.read_u32_va(va).unwrap_or(0)
    }

    fn read_bytes(&self, va: u32, len: usize) -> Vec<u8> {
        self.read_bytes_va(va, len).unwrap_or_default()
    }
}

impl MidiHeaderMemoryReader for LoadedImage {
    fn read_midi_u32(&self, va: u32) -> Result<u32> {
        self.read_u32_va(va)
    }
}

pub fn trace_entry_file(path: &Path, options: TraceOptions) -> Result<TraceOutcome> {
    let image = load_pe_image_file(path)?;
    TraceRunner::new(image, options).run()
}

#[derive(Clone)]
pub struct RuntimeSession {
    runner: TraceRunner,
    step_counter: usize,
}

impl RuntimeSession {
    pub fn portable_recovery_format() -> &'static str {
        recovery::PORTABLE_RECOVERY_FORMAT
    }

    pub fn portable_recovery_schema_version() -> u32 {
        recovery::PORTABLE_RECOVERY_SCHEMA_VERSION
    }

    pub fn from_exe_file(path: &Path, options: TraceOptions) -> Result<Self> {
        let image = load_pe_image_file(path)?;
        Self::from_loaded_image(image, options)
    }

    pub fn from_exe_bytes(
        source_name: impl AsRef<str>,
        exe_bytes: &[u8],
        options: TraceOptions,
    ) -> Result<Self> {
        let image = load_pe_image_bytes(Path::new(source_name.as_ref()), exe_bytes)?;
        Self::from_loaded_image(image, options)
    }

    pub fn from_exe_bytes_with_assets(
        source_name: impl AsRef<str>,
        exe_bytes: &[u8],
        assets: impl IntoIterator<Item = (String, Vec<u8>)>,
        options: TraceOptions,
    ) -> Result<Self> {
        let mut image = load_pe_image_bytes(Path::new(source_name.as_ref()), exe_bytes)?;
        for (name, data) in assets {
            image.insert_asset_bytes(name, data);
        }
        Self::from_loaded_image(image, options)
    }

    pub fn from_loaded_image(image: LoadedImage, mut options: TraceOptions) -> Result<Self> {
        options.continue_after_imports = true;
        options.record_events = false;
        Ok(Self {
            runner: TraceRunner::new(image, options),
            step_counter: 0,
        })
    }

    pub fn export_portable_recovery_checkpoint(&self) -> Result<Vec<u8>> {
        recovery::export_checkpoint(self)
    }

    pub fn import_portable_recovery_checkpoint(&mut self, bytes: &[u8]) -> Result<()> {
        recovery::import_checkpoint(self, bytes)
    }

    pub fn run_steps(&mut self, max_steps: usize) -> Result<RuntimeRunResult> {
        self.run_steps_inner(max_steps, false, true)
    }

    pub fn run_frame(&mut self, max_steps: usize) -> Result<RuntimeRunResult> {
        self.run_steps_inner(max_steps, true, true)
    }

    pub fn run_frame_light(&mut self, max_steps: usize) -> Result<RuntimeRunResult> {
        self.run_steps_inner(max_steps, true, false)
    }

    pub fn set_api_call_logging_enabled(&mut self, enabled: bool) {
        self.runner.options.record_api_calls = enabled;
        if !enabled {
            self.runner.runtime.api_calls.clear();
            self.runner.runtime.audio_api_calls.clear();
        }
    }

    pub fn set_key(&mut self, key: VirtualKey, down: bool) {
        self.runner.set_virtual_key(key, down);
        self.runner.enqueue_key_message(key, down);
    }

    pub fn set_key_by_name(&mut self, key: &str, down: bool) -> Result<()> {
        self.set_key(parse_virtual_key_name(key)?, down);
        Ok(())
    }

    pub fn key_is_down(&self, key: VirtualKey) -> bool {
        self.runner.runtime.keyboard_state[key.code() as usize] & 0x80 != 0
    }

    pub fn input_snapshot(&self) -> RuntimeInputSnapshot {
        input::runtime_input_snapshot(&self.runner.runtime.keyboard_state)
    }

    pub fn frame_counter(&self) -> u64 {
        self.runner.runtime.frame_counter
    }

    pub fn save_revision(&self) -> u32 {
        self.runner.runtime.save_revision
    }

    pub fn eip(&self) -> u32 {
        self.runner.cpu.eip
    }

    pub fn debug_snapshot(&self) -> DebugSnapshot {
        self.runner.capture_debug_snapshot()
    }

    pub fn display_frame(&self) -> Result<Option<FrameSnapshot>> {
        self.runner.capture_display_frame()
    }

    pub fn render_debug_snapshot(&self) -> Result<RenderDebugSnapshot> {
        self.runner.capture_render_debug_snapshot()
    }

    pub fn resource_stats(&self) -> RuntimeResourceStats {
        self.runner.resource_stats()
    }

    pub fn trace_start(&mut self, label: impl Into<String>) {
        self.runner.trace_start(label.into());
    }

    pub fn trace_probe_start(&mut self, label: impl Into<String>) {
        self.runner.trace_probe_start(label.into());
    }

    pub fn trace_probe_stop(&mut self) {
        self.runner.trace_probe_stop();
    }

    pub fn trace_value_probe_start(&mut self, config_json: impl AsRef<str>) -> Result<()> {
        self.runner.trace_value_probe_start(config_json.as_ref())
    }

    pub fn trace_value_probe_stop(&mut self) {
        self.runner.trace_value_probe_stop();
    }

    pub fn trace_stop(&mut self) {
        self.runner.trace_stop();
    }

    pub fn trace_clear(&mut self) {
        self.runner.trace_clear();
    }

    pub fn trace_export(&self) -> RuntimeTraceExport {
        self.runner.trace_export()
    }

    pub fn text_overlay_snapshot(&self) -> TextOverlaySnapshot {
        self.runner.capture_text_overlay_snapshot()
    }

    pub fn text_overlay_snapshot_for_frame(
        &self,
        frame: Option<&FrameSnapshot>,
    ) -> TextOverlaySnapshot {
        self.runner.capture_text_overlay_snapshot_for_frame(frame)
    }

    pub fn drain_audio_events(&mut self) -> Vec<AudioEvent> {
        std::mem::take(&mut self.runner.runtime.audio_events)
    }

    pub fn virtual_file_bytes(&self, path: &str) -> Option<&[u8]> {
        let canonical = canonical_virtual_file_path(path);
        self.runner
            .runtime
            .virtual_files
            .get(&canonical)
            .map(Vec::as_slice)
    }

    pub fn set_virtual_file_bytes(&mut self, path: &str, data: Vec<u8>) {
        let canonical = canonical_virtual_file_path(path);
        self.runner.runtime.virtual_files.insert(canonical, data);
    }

    pub fn delete_virtual_file(&mut self, path: &str) -> bool {
        let canonical = canonical_virtual_file_path(path);
        self.runner
            .runtime
            .virtual_files
            .remove(&canonical)
            .is_some()
    }

    pub fn executed_steps(&self) -> usize {
        self.step_counter
    }

    pub fn tick_count(&self) -> u32 {
        self.runner.runtime.tick_count
    }

    pub fn seed_time(&mut self, seed: u32) {
        let previous_seed = self.runner.runtime.time_seed_millis;
        self.runner.runtime.time_seed_millis = seed;
        self.runner.runtime.tick_count = self
            .runner
            .runtime
            .tick_count
            .wrapping_add(seed.wrapping_sub(previous_seed));
    }

    pub fn set_wall_clock_millis(&mut self, epoch_millis: u64) {
        self.runner.runtime.wall_clock_epoch_millis = Some(epoch_millis);
    }

    pub fn advance_time(&mut self, millis: u32) {
        self.runner.runtime.tick_count = self.runner.runtime.tick_count.wrapping_add(millis);
        self.runner.update_all_sound_buffer_playback();
    }

    fn run_steps_inner(
        &mut self,
        max_steps: usize,
        stop_on_frame_advance: bool,
        include_debug_snapshot: bool,
    ) -> Result<RuntimeRunResult> {
        let frame_counter_before = self.runner.runtime.frame_counter;
        let mut steps_executed = 0usize;
        let mut stopped = RuntimeStopReason::StepBudget;
        let mut cpu_clock_steps = 0usize;
        let mut first_direct_dirty_step: Option<usize> = None;
        let trace_enabled = self.runner.runtime.tracer.enabled;

        for _ in 0..max_steps {
            let step = self.step_counter;
            self.step_counter = self.step_counter.saturating_add(1);
            steps_executed = steps_executed.saturating_add(1);
            cpu_clock_steps = cpu_clock_steps.saturating_add(1);
            if cpu_clock_steps >= CPU_CLOCK_ACCOUNTING_BATCH {
                self.runner.advance_virtual_cpu_time(cpu_clock_steps);
                cpu_clock_steps = 0;
            }

            let trace_snapshot = trace_enabled
                .then(|| self.runner.trace_before_step(step))
                .flatten();
            let step_result = match self.runner.step(step) {
                Ok(result) => result,
                Err(err) => {
                    let eip = self.runner.cpu.eip;
                    stopped = RuntimeStopReason::UnsupportedOpcode(self.runner.unsupported(
                        step,
                        eip,
                        format!("execution error: {err}"),
                    ));
                    break;
                }
            };
            if trace_enabled {
                self.runner.trace_after_step(trace_snapshot);
            }

            match step_result {
                StepResult::Continue(_) => {
                    if stop_on_frame_advance
                        && self.runner.runtime.frame_counter != frame_counter_before
                    {
                        match self.runner.runtime.last_frame_advance_source {
                            FRAME_ADVANCE_PRIMARY_DIRTY | FRAME_ADVANCE_MEMORY_DIRTY => {
                                let first_step =
                                    *first_direct_dirty_step.get_or_insert(steps_executed);
                                if steps_executed.saturating_sub(first_step)
                                    >= PRIMARY_DIRTY_FRAME_COALESCE_STEPS
                                {
                                    stopped = RuntimeStopReason::FrameAdvanced {
                                        source: self.runner.runtime.last_frame_advance_source,
                                    };
                                    break;
                                }
                            }
                            _ => {
                                stopped = RuntimeStopReason::FrameAdvanced {
                                    source: self.runner.runtime.last_frame_advance_source,
                                };
                                break;
                            }
                        }
                    }
                }
                StepResult::MessageWait {
                    step,
                    eip,
                    tick_count,
                } => {
                    stopped = RuntimeStopReason::MessageWait {
                        step,
                        eip,
                        tick_count,
                    };
                    break;
                }
                StepResult::ImportHit(_, call) => {
                    stopped = RuntimeStopReason::ImportThunk {
                        step,
                        eip: call.eip,
                        return_va: call.return_va,
                        thunk: call.thunk,
                    };
                    break;
                }
                StepResult::Unsupported(opcode) => {
                    stopped = RuntimeStopReason::UnsupportedOpcode(opcode);
                    break;
                }
                StepResult::UnsupportedApi(api) => {
                    stopped = RuntimeStopReason::UnsupportedApi(api);
                    break;
                }
            }
        }
        if cpu_clock_steps != 0 {
            self.runner.advance_virtual_cpu_time(cpu_clock_steps);
        }

        self.runtime_result(
            steps_executed,
            frame_counter_before,
            stopped,
            include_debug_snapshot,
        )
    }

    fn runtime_result(
        &self,
        steps_executed: usize,
        frame_counter_before: u64,
        stopped: RuntimeStopReason,
        include_debug_snapshot: bool,
    ) -> Result<RuntimeRunResult> {
        let stop_triage = diagnostics::classify_runtime_stop(&stopped);
        Ok(RuntimeRunResult {
            steps_executed,
            frame_counter_before,
            frame_counter_after: self.runner.runtime.frame_counter,
            eip: self.runner.cpu.eip,
            stopped,
            stop_triage,
            input_snapshot: self.input_snapshot(),
            debug_snapshot: include_debug_snapshot.then(|| self.runner.capture_debug_snapshot()),
            display_frame: self.runner.capture_display_frame()?,
        })
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_exports;

pub fn write_trace_log(path: &Path, outcome: &TraceOutcome) -> Result<()> {
    fs::write(path, format_trace_log(outcome))?;
    Ok(())
}

pub fn format_trace_log(outcome: &TraceOutcome) -> String {
    let mut lines = Vec::new();
    lines.push("# Runtime M2 Entry Trace".to_string());
    lines.push(String::new());
    lines.push(format!("source: {}", outcome.source_path));
    lines.push(format!("entry_va: 0x{:08X}", outcome.entry_point_va));
    lines.push(format!("start_va: 0x{:08X}", outcome.start_va));
    lines.push(format!("max_steps: {}", outcome.max_steps));
    lines.push(format!("steps: {}", outcome.step_count));
    match &outcome.result {
        TraceResult::ImportThunk {
            step,
            eip,
            return_va,
            thunk,
        } => {
            lines.push("result: import-thunk".to_string());
            lines.push(format!("result_step: {step}"));
            lines.push(format!("result_eip: 0x{eip:08X}"));
            lines.push(format!("return_va: 0x{return_va:08X}"));
            lines.push(format!("import: {}!{}", thunk.dll, thunk.name));
            lines.push(format!("iat_va: 0x{:08X}", thunk.iat_va));
            lines.push(format!("stub_va: 0x{:08X}", thunk.stub_va));
        }
        TraceResult::UnsupportedOpcode(opcode) => {
            lines.push("result: unsupported-opcode".to_string());
            lines.push(format!("result_step: {}", opcode.step));
            lines.push(format!("result_eip: 0x{:08X}", opcode.eip));
            lines.push(format!("bytes: {}", opcode.bytes));
            lines.push(format!("reason: {}", opcode.reason));
            lines.push(format!(
                "registers: {}",
                format_registers(&opcode.registers)
            ));
        }
        TraceResult::UnsupportedApi(api) => {
            lines.push("result: unsupported-api".to_string());
            lines.push(format!("result_step: {}", api.step));
            lines.push(format!("result_eip: 0x{:08X}", api.eip));
            lines.push(format!("api: {}!{}", api.dll, api.name));
            lines.push(format!("registers: {}", format_registers(&api.registers)));
        }
        TraceResult::StepLimit { eip, registers } => {
            lines.push("result: step-limit".to_string());
            lines.push(format!("result_eip: 0x{eip:08X}"));
            lines.push(format!("registers: {}", format_registers(registers)));
        }
    }
    if let Some(frame) = &outcome.display_frame {
        lines.push(format!(
            "display_frame: {}x{} rgba={} frame_counter={}",
            frame.width,
            frame.height,
            frame.rgba.len(),
            frame.frame_counter
        ));
        if let Some(dirty) = frame.dirty {
            lines.push(format!(
                "display_dirty: {},{}-{},{}",
                dirty.left, dirty.top, dirty.right, dirty.bottom
            ));
        }
    } else {
        lines.push("display_frame: none".to_string());
    }
    lines.push(format!(
        "debug_snapshot: render_enabled=0x{:08X} logo_anim_enabled={} pending_palette_refresh=0x{:08X} held=0x{:04X} pressed=0x{:04X} previous=0x{:04X} keys(return=0x{:02X},esc=0x{:02X},space=0x{:02X},z=0x{:02X},x=0x{:02X},c=0x{:02X},shift=0x{:02X},control=0x{:02X},left=0x{:02X},right=0x{:02X},up=0x{:02X},down=0x{:02X}) sound_buffers={} sound_slots={} lookup(table={},found={},target={:?},probe={:?})",
        outcome.debug_snapshot.render_enabled,
        outcome.debug_snapshot.logo_anim_enabled,
        outcome.debug_snapshot.pending_palette_refresh,
        outcome.debug_snapshot.input_held_bits,
        outcome.debug_snapshot.input_pressed_bits,
        outcome.debug_snapshot.input_previous_bits,
        outcome.debug_snapshot.internal_return,
        outcome.debug_snapshot.internal_escape,
        outcome.debug_snapshot.internal_space,
        outcome.debug_snapshot.internal_z,
        outcome.debug_snapshot.internal_x,
        outcome.debug_snapshot.internal_c,
        outcome.debug_snapshot.internal_shift,
        outcome.debug_snapshot.internal_control,
        outcome.debug_snapshot.internal_left,
        outcome.debug_snapshot.internal_right,
        outcome.debug_snapshot.internal_up,
        outcome.debug_snapshot.internal_down,
        outcome.debug_snapshot.sound_buffers.len(),
        outcome.debug_snapshot.sound_slots.len(),
        outcome.debug_snapshot.last_lookup_table,
        outcome.debug_snapshot.last_lookup_found,
        outcome.debug_snapshot.last_lookup_target,
        outcome.debug_snapshot.last_lookup_probe
    ));
    lines.push(String::new());
    lines.push("## Events".to_string());
    lines.push(String::new());
    for event in &outcome.events {
        let mut line = format!(
            "{:04} 0x{:08X} {:<23} {}",
            event.step, event.eip, event.bytes, event.instruction
        );
        if let Some(stack) = &event.stack {
            line.push_str(&format!(
                " ; stack {} value=0x{:08X} esp 0x{:08X}->0x{:08X}",
                stack.action, stack.value, stack.esp_before, stack.esp_after
            ));
        }
        lines.push(line);
    }
    if !outcome.api_calls.is_empty() {
        lines.push(String::new());
        lines.push("## API Calls".to_string());
        lines.push(String::new());
        for call in &outcome.api_calls {
            let args = call
                .args
                .iter()
                .map(|arg| format!("0x{arg:08X}"))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "{:04} 0x{:08X} {}!{}({}) => 0x{:08X}; pop={}; {}",
                call.step,
                call.eip,
                call.dll,
                call.name,
                args,
                call.result,
                call.stack_pop_bytes,
                call.detail
            ));
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

#[derive(Clone)]
struct TraceRunner {
    image: LoadedImage,
    cpu: CpuState,
    options: TraceOptions,
    events: Vec<TraceEvent>,
    runtime: RuntimeState,
}

#[derive(Clone)]
struct RuntimeState {
    api_calls: Vec<ApiCallEvent>,
    audio_api_calls: Vec<ApiCallEvent>,
    audio_events: Vec<AudioEvent>,
    com_stubs: BTreeMap<u32, ComStub>,
    com_objects: BTreeMap<u32, VirtualComObject>,
    next_scratch: u32,
    heap_allocations: BTreeMap<u32, usize>,
    heap_free_blocks: Vec<(u32, usize)>,
    next_handle: u32,
    next_hwnd: u32,
    active_hwnd: u32,
    tick_count: u32,
    cpu_time_step_remainder: usize,
    time_seed_millis: u32,
    wall_clock_epoch_millis: Option<u64>,
    fonts: BTreeMap<u32, VirtualFont>,
    process_heap: u32,
    command_line_va: Option<u32>,
    files: BTreeMap<u32, VirtualFile>,
    virtual_files: BTreeMap<String, Vec<u8>>,
    save_revision: u32,
    class_wnd_procs: BTreeMap<String, u32>,
    windows: BTreeMap<u32, VirtualWindow>,
    surfaces: BTreeMap<u32, VirtualSurface>,
    surface_labels: BTreeMap<u32, SurfaceTraceLabel>,
    resource_handles: BTreeMap<u32, ResourceTraceInfo>,
    resource_memory_ranges: VecDeque<ResourceMemoryRange>,
    palettes: BTreeMap<u32, VirtualPalette>,
    sound_buffers: BTreeMap<u32, VirtualSoundBuffer>,
    midi_streams: BTreeMap<u32, VirtualMidiStream>,
    dcs: BTreeMap<u32, VirtualDc>,
    text_draws: Vec<VirtualTextDraw>,
    last_left_status_text: Option<VirtualTextDraw>,
    display_width: u32,
    display_height: u32,
    display_bpp: u32,
    frame_counter: u64,
    last_frame_advance_source: u8,
    fast_sprite_blt_log_frame: u64,
    fast_sprite_blt_log_count: u32,
    keyboard_state: [u8; 256],
    async_key_pressed: [bool; 256],
    message_queue: Vec<VirtualMessage>,
    next_input_event: usize,
    timer_message_enabled: bool,
    timer_handle: u32,
    timer_message_hwnd: u32,
    timer_message_id: u32,
    timer_message_wparam: u32,
    timer_message_lparam: u32,
    timer_period_ms: u32,
    last_timer_message_tick: u32,
    last_lookup_table: u32,
    last_lookup_found: bool,
    last_lookup_target: String,
    last_lookup_probe: String,
    tracer: RuntimeTracer,
}

#[derive(Debug, Clone)]
struct SurfaceTraceLabel {
    resource_name: String,
    resource_type: String,
    resource_slot: Option<String>,
    archive_path: Option<String>,
    archive_offset: Option<u32>,
    archive_size: Option<u32>,
    source_start: Option<u32>,
    source_end: Option<u32>,
    pixel_hash: Option<String>,
    palette_hash: Option<String>,
}

#[derive(Debug, Clone)]
struct ResourceTraceInfo {
    resource_name: String,
    resource_type: String,
    archive_path: String,
    archive_offset: u32,
    archive_size: u32,
    resource_hash: String,
}

#[derive(Debug, Clone)]
struct ResourceMemoryRange {
    start: u32,
    end: u32,
    resource_name: String,
    resource_type: String,
    archive_path: Option<String>,
    archive_offset: Option<u32>,
    archive_size: Option<u32>,
    source_start: Option<u32>,
    source_end: Option<u32>,
    pixel_hash: Option<String>,
}

#[derive(Clone)]
struct RuntimeTracer {
    enabled: bool,
    active: bool,
    trace_id: String,
    profiles: Vec<String>,
    trigger: Option<String>,
    start_frame: Option<u64>,
    end_frame: Option<u64>,
    capture_until_frame: Option<u64>,
    manual_capture: bool,
    probe_enabled: bool,
    probe_label: Option<String>,
    value_probe: Option<RuntimeValueProbe>,
    next_seq: u64,
    pre_frames: u64,
    post_frames: u64,
    watch_stride_steps: usize,
    last_vm_sample: Option<RuntimeTraceVmSample>,
    rolling: VecDeque<RuntimeTraceEvent>,
    events: Vec<RuntimeTraceEvent>,
    max_events: usize,
}

impl Default for RuntimeTracer {
    fn default() -> Self {
        Self {
            enabled: false,
            active: false,
            trace_id: "trace".to_string(),
            profiles: vec![
                "vm-core".to_string(),
                "selected-root".to_string(),
                "descriptor-stack".to_string(),
                "field".to_string(),
                "resource".to_string(),
            ],
            trigger: None,
            start_frame: None,
            end_frame: None,
            capture_until_frame: None,
            manual_capture: false,
            probe_enabled: false,
            probe_label: None,
            value_probe: None,
            next_seq: 0,
            pre_frames: 60,
            post_frames: 180,
            watch_stride_steps: 1024,
            last_vm_sample: None,
            rolling: VecDeque::new(),
            events: Vec::new(),
            max_events: 200_000,
        }
    }
}

#[derive(Clone)]
struct RuntimeValueProbe {
    label: String,
    values: Vec<u32>,
    candidates: Vec<RuntimeValueProbeCandidate>,
    scan_stride_steps: usize,
}

#[derive(Clone)]
struct RuntimeValueProbeCandidate {
    address: u32,
    width: usize,
    initial: u32,
    last: u32,
    range: String,
}

#[derive(Debug, Deserialize)]
struct RuntimeValueProbeRequest {
    label: Option<String>,
    values: Option<Vec<u32>>,
    widths: Option<Vec<usize>>,
    #[serde(default, alias = "includeScratch")]
    include_scratch: bool,
    #[serde(default, alias = "includeStack")]
    include_stack: bool,
    #[serde(alias = "maxCandidates")]
    max_candidates: Option<usize>,
    #[serde(alias = "scanStrideSteps")]
    scan_stride_steps: Option<usize>,
}

#[derive(Debug, Clone)]
struct RuntimeTraceStepSnapshot {
    step: usize,
    pc: u32,
    values: Vec<RuntimeTraceWatchedValue>,
}

#[derive(Debug, Clone)]
struct RuntimeTraceWatchedValue {
    symbol: String,
    address: u32,
    width: usize,
    bytes: Vec<u8>,
    object: Option<u32>,
    field: Option<&'static str>,
}

#[derive(Debug, Clone, Copy)]
struct RuntimeTraceWatch {
    symbol: &'static str,
    address: u32,
    width: usize,
}

#[derive(Debug, Clone, Copy)]
struct RuntimeTraceFunction {
    address: u32,
    name: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct RuntimeTraceObjectField {
    offset: u32,
    name: &'static str,
    width: usize,
}

#[derive(Debug, Clone)]
struct RuntimeTraceVmSample {
    runner: u32,
    object: u32,
    stream: u32,
    opcode: Option<u8>,
}

const TRACE_FUNCTIONS: &[RuntimeTraceFunction] = &[
    RuntimeTraceFunction {
        address: 0x0040_2321,
        name: "genericVmRunner",
    },
    RuntimeTraceFunction {
        address: 0x0040_2360,
        name: "nestedVmRunner",
    },
    RuntimeTraceFunction {
        address: 0x0043_1FE8,
        name: "activeDescriptorAdd",
    },
    RuntimeTraceFunction {
        address: 0x0043_2323,
        name: "activeDescriptorRebuild",
    },
    RuntimeTraceFunction {
        address: 0x0043_2541,
        name: "activeDescriptorRemove",
    },
    RuntimeTraceFunction {
        address: 0x0040_6DBB,
        name: "selectorByteWriter",
    },
    RuntimeTraceFunction {
        address: SELECTED_ROOT_EXECUTOR_FUNCTION_VA,
        name: "selectedRootExecutor",
    },
    RuntimeTraceFunction {
        address: 0x0041_1476,
        name: "fieldTickRoute",
    },
    RuntimeTraceFunction {
        address: 0x0043_022D,
        name: "fieldMovementController",
    },
    RuntimeTraceFunction {
        address: 0x0042_2D74,
        name: "inputPoll",
    },
    RuntimeTraceFunction {
        address: 0x0042_7730,
        name: "rng",
    },
    RuntimeTraceFunction {
        address: 0x0042_449C,
        name: "mapResourceLoader",
    },
    RuntimeTraceFunction {
        address: 0x0042_3A2F,
        name: "resourceMiniStreamRunner",
    },
];

const TRACE_WATCH_PC_RANGES: &[(u32, u32)] = &[
    (0x0040_2321, 0x0040_2500),
    (0x0040_6D00, 0x0040_6F00),
    (0x0040_AD00, 0x0040_AF00),
    (0x0042_2D74, 0x0042_2E40),
    (0x0043_022D, 0x0043_1020),
    (0x0043_19F8, 0x0043_1D10),
    (0x0043_1FE8, 0x0043_2600),
];

const TRACE_ABSOLUTE_WATCHES: &[RuntimeTraceWatch] = &[
    RuntimeTraceWatch {
        symbol: "selected_root",
        address: SELECTED_ROOT_VA,
        width: 4,
    },
    RuntimeTraceWatch {
        symbol: "selector_a",
        address: 0x0045_76DA,
        width: 1,
    },
    RuntimeTraceWatch {
        symbol: "selector_b",
        address: 0x0045_76DB,
        width: 1,
    },
    RuntimeTraceWatch {
        symbol: "active_descriptor_count",
        address: 0x0045_76E8,
        width: 1,
    },
    RuntimeTraceWatch {
        symbol: "active_descriptor_id_order",
        address: 0x0045_76E9,
        width: 4,
    },
    RuntimeTraceWatch {
        symbol: "field_view_x",
        address: FIELD_VIEW_X_VA,
        width: 2,
    },
    RuntimeTraceWatch {
        symbol: "field_view_y",
        address: FIELD_VIEW_Y_VA,
        width: 2,
    },
    RuntimeTraceWatch {
        symbol: "field_map_width",
        address: FIELD_MAP_WIDTH_VA,
        width: 2,
    },
    RuntimeTraceWatch {
        symbol: "field_map_height",
        address: FIELD_MAP_HEIGHT_VA,
        width: 2,
    },
    RuntimeTraceWatch {
        symbol: "field_camera_move_direction",
        address: FIELD_CAMERA_MOVE_DIRECTION_VA,
        width: 1,
    },
    RuntimeTraceWatch {
        symbol: "input_held",
        address: 0x0059_E310,
        width: 2,
    },
    RuntimeTraceWatch {
        symbol: "input_edge",
        address: 0x0059_E312,
        width: 2,
    },
];

const TRACE_TABLE_WATCHES: &[(&str, u32, usize, usize)] = &[
    ("active_slot_ptr", 0x0059_DB30, 16, 4),
    ("runtime_object_ptr", 0x0059_DD70, 16, 4),
    ("descriptor_slot", 0x0045_7750, 32, 4),
];

const TRACE_OBJECT_FIELDS: &[RuntimeTraceObjectField] = &[
    RuntimeTraceObjectField {
        offset: 0x40,
        name: "+0x40_current_stream",
        width: 4,
    },
    RuntimeTraceObjectField {
        offset: 0x44,
        name: "+0x44_return_stack",
        width: 4,
    },
    RuntimeTraceObjectField {
        offset: 0x5C,
        name: "+0x5c_return_depth",
        width: 2,
    },
    RuntimeTraceObjectField {
        offset: 0x62,
        name: "+0x62_timer_state",
        width: 2,
    },
    RuntimeTraceObjectField {
        offset: 0x64,
        name: "+0x64_delayed_stream",
        width: 4,
    },
    RuntimeTraceObjectField {
        offset: FIELD_OBJECT_DIRECTION_OFFSET,
        name: "+0x68_direction",
        width: 4,
    },
    RuntimeTraceObjectField {
        offset: 0xB0,
        name: "+0xb0_script_ptr",
        width: 4,
    },
    RuntimeTraceObjectField {
        offset: FIELD_OBJECT_WIDTH_TILES_OFFSET,
        name: "+0xe6_width_tiles",
        width: 1,
    },
    RuntimeTraceObjectField {
        offset: FIELD_OBJECT_HEIGHT_TILES_OFFSET,
        name: "+0xe7_height_tiles",
        width: 1,
    },
    RuntimeTraceObjectField {
        offset: FIELD_OBJECT_TILE_X_OFFSET,
        name: "+0xe8_tile_x",
        width: 2,
    },
    RuntimeTraceObjectField {
        offset: FIELD_OBJECT_TILE_Y_OFFSET,
        name: "+0xea_tile_y",
        width: 2,
    },
    RuntimeTraceObjectField {
        offset: 0xEC,
        name: "+0xec_interaction_candidate",
        width: 4,
    },
];

fn trace_trigger_for_symbol(symbol: &str, field: Option<&str>) -> Option<&'static str> {
    if symbol == "selected_root" {
        return Some("selected-root-write");
    }
    if symbol == "input_edge" || symbol == "input_held" {
        return Some("input-edge");
    }
    if symbol.starts_with("field_") {
        return Some("field-state");
    }
    if field == Some("+0x40_current_stream") || field == Some("+0xb0_script_ptr") {
        return Some("object-stream-write");
    }
    if matches!(
        field,
        Some("+0x68_direction")
            | Some("+0xe6_width_tiles")
            | Some("+0xe7_height_tiles")
            | Some("+0xe8_tile_x")
            | Some("+0xea_tile_y")
    ) {
        return Some("field-object-state");
    }
    None
}

fn sanitize_trace_id(value: &str) -> String {
    let trimmed = value.trim();
    let mut out = String::new();
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "trace".to_string()
    } else {
        out
    }
}

fn hex32(value: u32) -> String {
    format!("0x{value:08X}")
}

fn hex8(value: u8) -> String {
    format!("0x{value:02X}")
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn save_slot_number_from_path(path: &str) -> Option<u32> {
    let canonical = canonical_virtual_file_path(path);
    let file_name = canonical.rsplit('\\').next().unwrap_or(canonical.as_str());
    let slot = file_name
        .strip_prefix("savedat")
        .and_then(|rest| rest.strip_suffix(".dat"))?
        .parse::<u32>()
        .ok()?;
    (1..=6).contains(&slot).then_some(slot)
}

fn trace_api_source(call: &ApiCallEvent) -> Option<String> {
    if call.name.ends_with("::BltFast") {
        return call.args.get(3).copied().map(hex32);
    }
    if call.name.ends_with("::Blt") {
        return call
            .args
            .get(2)
            .copied()
            .filter(|value| *value != 0)
            .map(hex32);
    }
    None
}

fn trace_api_destination(call: &ApiCallEvent) -> Option<String> {
    if call.name.ends_with("::BltFast")
        || call.name.ends_with("::Blt")
        || call.name.ends_with("::Flip")
    {
        return call.args.first().copied().map(hex32);
    }
    None
}

fn trace_api_source_handle(call: &ApiCallEvent) -> Option<u32> {
    if call.name.ends_with("::BltFast") {
        return call.args.get(3).copied().filter(|value| *value != 0);
    }
    if call.name.ends_with("::Blt") {
        return call.args.get(2).copied().filter(|value| *value != 0);
    }
    None
}

fn trace_api_destination_handle(call: &ApiCallEvent) -> Option<u32> {
    if call.name.ends_with("::BltFast")
        || call.name.ends_with("::Blt")
        || call.name.ends_with("::Flip")
    {
        return call.args.first().copied().filter(|value| *value != 0);
    }
    None
}

fn trace_api_detail_caller(detail: &str) -> Option<u32> {
    let marker = "caller=0x";
    let start = detail.find(marker)? + marker.len();
    let hex = detail[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_hexdigit())
        .collect::<String>();
    if hex.is_empty() {
        return None;
    }
    u32::from_str_radix(&hex, 16).ok()
}

fn trace_api_detail_src_rect(detail: &str) -> Option<SurfaceRect> {
    let marker = "srcRect=";
    let start = detail.find(marker)? + marker.len();
    let rect_text = detail[start..].split_whitespace().next()?;
    let parts = rect_text
        .split(',')
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    let [left, top, right, bottom]: [u32; 4] = parts.try_into().ok()?;
    Some(
        SurfaceRect {
            left,
            top,
            right,
            bottom,
        }
        .normalized(),
    )
}

fn trace_text_preview(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| {
            if byte.is_ascii_graphic() || *byte == b' ' {
                char::from(*byte)
            } else {
                '.'
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
struct VirtualMessage {
    hwnd: u32,
    message: u32,
    wparam: u32,
    lparam: u32,
    time: u32,
    pt_x: u32,
    pt_y: u32,
}

struct DeferredCall {
    target: u32,
    args: Vec<u32>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize, Serialize)]
struct VirtualWindow {
    class_name: String,
    title: String,
    wnd_proc: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct ComStub {
    interface: String,
    method: String,
    arg_count: usize,
    action: ComAction,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct VirtualComObject {
    kind: ComObjectKind,
    ref_count: u32,
    vtable: u32,
    allocations: Vec<u32>,
    stubs: Vec<u32>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[allow(clippy::enum_variant_names)]
enum ComObjectKind {
    DirectDraw,
    DirectSound,
    DirectDrawClipper,
    DirectDrawPalette,
    DirectDrawSurface,
    DirectSoundBuffer,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
enum ComAction {
    QueryInterface,
    AddRef,
    Release,
    DirectDrawCreateClipper,
    DirectDrawCreatePalette,
    DirectDrawCreateSurface,
    DirectDrawSetCooperativeLevel,
    DirectDrawSetDisplayMode,
    SurfaceBlt,
    SurfaceBltFast,
    SurfaceFlip,
    SurfaceGetAttachedSurface,
    SurfaceGetDc,
    SurfaceGetSurfaceDesc,
    SurfaceLock,
    SurfaceReleaseDc,
    SurfaceSetColorKey,
    SurfaceSetPalette,
    SurfaceUnlock,
    PaletteSetEntries,
    DirectSoundCreateSoundBuffer,
    DirectSoundSetCooperativeLevel,
    SoundBufferGetCaps,
    SoundBufferGetCurrentPosition,
    SoundBufferGetFormat,
    SoundBufferGetStatus,
    SoundBufferLock,
    SoundBufferPlay,
    SoundBufferSetCurrentPosition,
    SoundBufferSetFormat,
    SoundBufferSetVolume,
    SoundBufferSetPan,
    SoundBufferSetFrequency,
    SoundBufferStop,
    SoundBufferUnlock,
    SoundBufferRestore,
    Noop,
}

const DDSD_CAPS: u32 = 0x0000_0001;
const DDSD_HEIGHT: u32 = 0x0000_0002;
const DDSD_WIDTH: u32 = 0x0000_0004;
const DDSD_PITCH: u32 = 0x0000_0008;
const DDSD_LPSURFACE: u32 = 0x0000_0800;
const DDSD_PIXELFORMAT: u32 = 0x0000_1000;
const DDSCAPS_BACKBUFFER: u32 = 0x0000_0004;
const DDSCAPS_PRIMARYSURFACE: u32 = 0x0000_0200;
const DDBLT_COLORFILL: u32 = 0x0000_0400;
const DDBLT_KEYSRC: u32 = 0x0000_8000;
const DDBLT_KEYSRCOVERRIDE: u32 = 0x0001_0000;
const DDBLTFAST_SRCCOLORKEY: u32 = 0x0000_0001;
const DDCKEY_SRCBLT: u32 = 0x0000_0008;
const DDPF_PALETTEINDEXED8: u32 = 0x0000_0020;
const DDPF_RGB: u32 = 0x0000_0040;
const DSBPLAY_LOOPING: u32 = 0x0000_0001;
const DSBLOCK_ENTIREBUFFER: u32 = 0x0000_0002;
const SOUND_MANAGER_SLOT_BASE: u32 = 0x0058_D618;
const SOUND_MANAGER_SLOT_COUNT: u32 = 16;
const SOUND_MANAGER_SLOT_STRIDE: u32 = 0x1A;
const SOUND_MANAGER_SLOT_SOUND_ID: u32 = 0x06;
const SOUND_MANAGER_SLOT_VARIANT: u32 = 0x08;
const SOUND_MANAGER_SLOT_ACTIVE: u32 = 0x0A;
const SOUND_MANAGER_SLOT_SEQUENCE: u32 = 0x0C;
const SOUND_MANAGER_STALE_COMPLETED_SLOT_FRAMES: u64 = 32;
const MIDIHDR_FLAGS_OFFSET: u32 = 0x10;
const MHDR_DONE: u32 = 0x0000_0001;
const MHDR_PREPARED: u32 = 0x0000_0002;
const MHDR_INQUEUE: u32 = 0x0000_0004;
const MHDR_ISSTRM: u32 = 0x0000_0008;
const MOM_DONE: u32 = 0x0000_03C9;
const CALLBACK_FUNCTION: u32 = 0x0003_0000;
const MIDI_EVENT_PARSER_VA: u32 = 0x0042_E44C;
const MIDI_VLQ_READER_VA: u32 = 0x0042_E88E;
const MIDI_EVENT_SINK_VA: u32 = 0x0042_E919;
const MIDI_STREAM_PREVIOUS_TICK_VA: u32 = 0x0055_B7C8;
const MIDI_STREAM_BLOCK_HEAD_VA: u32 = 0x0055_B7CC;
const MIDI_STREAM_BLOCK_TAIL_VA: u32 = 0x0055_B7D0;
const MIDI_STREAM_LOOP_TICK_VA: u32 = 0x0055_B7D4;
const MIDI_STREAM_BLOCK_STOP_VA: u32 = 0x0055_B7D8;
const MIDI_STREAM_BLOCK_SIZE: usize = 0x4018;
const MIDI_TIME_DIVISION_VA: u32 = 0x0055_B7B5;
const GENERIC_WRITE: u32 = 0x4000_0000;
const CREATE_NEW: u32 = 1;
const CREATE_ALWAYS: u32 = 2;
const OPEN_EXISTING: u32 = 3;
const OPEN_ALWAYS: u32 = 4;
const TRUNCATE_EXISTING: u32 = 5;
const KST_OFFSET_MILLIS: u64 = 9 * 60 * 60 * 1000;
const WINDOWS_UNIX_EPOCH_MILLIS: u64 = 11_644_473_600_000;

const PM_REMOVE: u32 = 0x0001;
const WM_QUIT: u32 = 0x0012;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_TIMER: u32 = 0x0113;
const WM_USER: u32 = 0x0400;

impl TraceRunner {
    fn new(image: LoadedImage, options: TraceOptions) -> Self {
        let mut options = options;
        options.input_events.sort_by_key(|event| event.step);
        let start_va = options.start_va.unwrap_or(image.entry_point_va);
        let cpu = CpuState {
            eax: 0,
            ebx: 0,
            ecx: 0,
            edx: 0,
            esi: 0,
            edi: 0,
            ebp: 0,
            esp: image.stack_base() + image.stack_size() - 0x100,
            eip: start_va,
            eflags: 0x0000_0202,
            fs0: 0,
        };
        let mut runner = Self {
            image,
            cpu,
            options,
            events: Vec::new(),
            runtime: RuntimeState {
                api_calls: Vec::new(),
                audio_api_calls: Vec::new(),
                audio_events: Vec::new(),
                com_stubs: BTreeMap::new(),
                com_objects: BTreeMap::new(),
                next_scratch: SCRATCH_BASE + 0x1000,
                heap_allocations: BTreeMap::new(),
                heap_free_blocks: Vec::new(),
                next_handle: 0x2000_0000,
                next_hwnd: 0x3000_0000,
                active_hwnd: 0,
                tick_count: 0,
                cpu_time_step_remainder: 0,
                time_seed_millis: 0,
                wall_clock_epoch_millis: None,
                fonts: BTreeMap::new(),
                process_heap: 0x2000,
                command_line_va: None,
                files: BTreeMap::new(),
                virtual_files: BTreeMap::new(),
                save_revision: 0,
                class_wnd_procs: BTreeMap::new(),
                windows: BTreeMap::new(),
                surfaces: BTreeMap::new(),
                surface_labels: BTreeMap::new(),
                resource_handles: BTreeMap::new(),
                resource_memory_ranges: VecDeque::new(),
                palettes: BTreeMap::new(),
                sound_buffers: BTreeMap::new(),
                midi_streams: BTreeMap::new(),
                dcs: BTreeMap::new(),
                text_draws: Vec::new(),
                last_left_status_text: None,
                display_width: 640,
                display_height: 480,
                display_bpp: 8,
                frame_counter: 0,
                last_frame_advance_source: FRAME_ADVANCE_NONE,
                fast_sprite_blt_log_frame: u64::MAX,
                fast_sprite_blt_log_count: 0,
                keyboard_state: [0; 256],
                async_key_pressed: [false; 256],
                message_queue: Vec::new(),
                next_input_event: 0,
                timer_message_enabled: false,
                timer_handle: 0,
                timer_message_hwnd: 0,
                timer_message_id: WM_USER,
                timer_message_wparam: 0,
                timer_message_lparam: 0,
                timer_period_ms: 49,
                last_timer_message_tick: 0,
                last_lookup_table: 0,
                last_lookup_found: false,
                last_lookup_target: String::new(),
                last_lookup_probe: String::new(),
                tracer: RuntimeTracer::default(),
            },
        };
        runner.seed_initial_input();
        runner
    }

    fn run(mut self) -> Result<TraceOutcome> {
        let start_va = self.cpu.eip;
        for step in 0..self.options.max_steps {
            let step_result = match self.step(step) {
                Ok(result) => result,
                Err(err) => {
                    let eip = self.cpu.eip;
                    let opcode = self.unsupported(step, eip, format!("execution error: {err}"));
                    return Ok(self.outcome(start_va, TraceResult::UnsupportedOpcode(opcode)));
                }
            };
            match step_result {
                StepResult::Continue(event) => self.events.push(event),
                StepResult::MessageWait {
                    step: _,
                    eip,
                    tick_count: _,
                } => {
                    let registers = self.cpu;
                    return Ok(self.outcome(start_va, TraceResult::StepLimit { eip, registers }));
                }
                StepResult::ImportHit(event, call) => {
                    self.events.push(event);
                    return Ok(self.outcome(
                        start_va,
                        TraceResult::ImportThunk {
                            step,
                            eip: call.eip,
                            return_va: call.return_va,
                            thunk: call.thunk,
                        },
                    ));
                }
                StepResult::Unsupported(opcode) => {
                    return Ok(self.outcome(start_va, TraceResult::UnsupportedOpcode(opcode)));
                }
                StepResult::UnsupportedApi(api) => {
                    return Ok(self.outcome(start_va, TraceResult::UnsupportedApi(api)));
                }
            }
        }

        let eip = self.cpu.eip;
        let registers = self.cpu;
        Ok(self.outcome(start_va, TraceResult::StepLimit { eip, registers }))
    }

    fn outcome(self, start_va: u32, result: TraceResult) -> TraceOutcome {
        let display_frame = self.capture_display_frame().ok().flatten();
        let debug_snapshot = self.capture_debug_snapshot();
        TraceOutcome {
            source_path: self.image.source_path,
            entry_point_va: self.image.entry_point_va,
            start_va,
            max_steps: self.options.max_steps,
            step_count: self.events.len(),
            events: self.events,
            api_calls: self.runtime.api_calls,
            display_frame,
            debug_snapshot,
            result,
        }
    }

    fn capture_debug_snapshot(&self) -> DebugSnapshot {
        debug_snapshot::assemble_debug_snapshot(debug_snapshot::DebugSnapshotParts {
            render_enabled: self.image.read_u32_va(0x0044_0428).unwrap_or(0),
            logo_anim_enabled: self.image.read_u8_va(0x0045_7747).unwrap_or(0),
            pending_palette_refresh: self.image.read_u32_va(0x0055_9D98).unwrap_or(0),
            message_queue_len: self.runtime.message_queue.len(),
            timer_message_enabled: self.runtime.timer_message_enabled,
            timer_handle: self.runtime.timer_handle,
            timer_message_id: self.runtime.timer_message_id,
            timer_message_wparam: self.runtime.timer_message_wparam,
            timer_period_ms: self.runtime.timer_period_ms,
            last_timer_message_tick: self.runtime.last_timer_message_tick,
            input_held_bits: self.image.read_u16_va(0x0059_E310).unwrap_or(0),
            input_pressed_bits: self.image.read_u16_va(0x0059_E312).unwrap_or(0),
            input_previous_bits: self.image.read_u16_va(0x0055_B2AC).unwrap_or(0),
            internal_return: self.image.read_u8_va(0x0055_B884).unwrap_or(0),
            internal_escape: self.image.read_u8_va(0x0055_B869).unwrap_or(0),
            internal_space: self.image.read_u8_va(0x0055_B8A1).unwrap_or(0),
            internal_z: self.image.read_u8_va(0x0055_B894).unwrap_or(0),
            internal_x: self.image.read_u8_va(0x0055_B895).unwrap_or(0),
            internal_c: self.image.read_u8_va(0x0055_B896).unwrap_or(0),
            internal_shift: self.image.read_u8_va(0x0055_B892).unwrap_or(0),
            internal_control: self.image.read_u8_va(0x0055_B885).unwrap_or(0),
            internal_left: self.image.read_u8_va(0x0055_B933).unwrap_or(0),
            internal_right: self.image.read_u8_va(0x0055_B935).unwrap_or(0),
            internal_up: self.image.read_u8_va(0x0055_B930).unwrap_or(0),
            internal_down: self.image.read_u8_va(0x0055_B938).unwrap_or(0),
            sound_buffers: self.sound_buffer_debug_snapshots(),
            sound_slots: self.sound_slot_debug_snapshots(),
            midi_streams: self.midi_stream_debug_snapshots(),
            memory_watch: self.memory_watch_debug_snapshots(),
            script_objects: self.script_object_debug_snapshots(),
            last_lookup_table: self.runtime.last_lookup_table,
            last_lookup_found: self.runtime.last_lookup_found,
            last_lookup_target: self.runtime.last_lookup_target.clone(),
            last_lookup_probe: self.runtime.last_lookup_probe.clone(),
        })
    }

    fn memory_watch_debug_snapshots(&self) -> Vec<MemoryWatchDebugSnapshot> {
        debug_snapshot::memory_watch_debug_snapshots(&self.image)
    }

    fn script_object_debug_snapshots(&self) -> Vec<ScriptObjectDebugSnapshot> {
        debug_snapshot::script_object_debug_snapshots(&self.image)
    }

    fn sound_buffer_debug_snapshots(&self) -> Vec<SoundBufferDebugSnapshot> {
        self.runtime
            .sound_buffers
            .iter()
            .map(|(&object, buffer)| debug_snapshot::sound_buffer_debug_snapshot(object, buffer))
            .collect()
    }

    fn midi_stream_debug_snapshots(&self) -> Vec<MidiStreamDebugSnapshot> {
        self.runtime
            .midi_streams
            .iter()
            .map(|(&handle, stream)| debug_snapshot::midi_stream_debug_snapshot(handle, stream))
            .collect()
    }

    fn resource_stats(&self) -> RuntimeResourceStats {
        RuntimeResourceStats {
            surface_count: self.runtime.surfaces.len(),
            palette_count: self.runtime.palettes.len(),
            sound_buffer_count: self.runtime.sound_buffers.len(),
            midi_stream_count: self.runtime.midi_streams.len(),
            com_object_count: self.runtime.com_objects.len(),
            com_stub_count: self.runtime.com_stubs.len(),
            heap_allocation_count: self.runtime.heap_allocations.len(),
            heap_free_block_count: self.runtime.heap_free_blocks.len(),
            scratch_used_bytes: self
                .runtime
                .next_scratch
                .saturating_sub(self.image.scratch_base()),
            audio_event_count: self.runtime.audio_events.len(),
            audio_api_call_count: self.runtime.audio_api_calls.len(),
            api_call_count: self.runtime.api_calls.len(),
            text_draw_count: self.runtime.text_draws.len(),
            message_queue_len: self.runtime.message_queue.len(),
        }
    }

    fn trace_start(&mut self, label: String) {
        let trace_id = sanitize_trace_id(&label);
        self.runtime.tracer = RuntimeTracer {
            enabled: true,
            active: true,
            trace_id,
            trigger: Some("manual-start".to_string()),
            start_frame: Some(self.runtime.frame_counter),
            manual_capture: true,
            ..RuntimeTracer::default()
        };
        self.trace_emit(RuntimeTraceEvent {
            event: "trace-start".to_string(),
            trigger: Some("manual-start".to_string()),
            notes: Some("capture started immediately".to_string()),
            ..self.trace_event_base(0, self.cpu.eip)
        });
        self.trace_surface_inventory(0, self.cpu.eip);
    }

    fn trace_probe_start(&mut self, label: String) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let probe_label = sanitize_trace_id(&label);
        let profile = format!("probe:{probe_label}");
        if !self
            .runtime
            .tracer
            .profiles
            .iter()
            .any(|item| item == &profile)
        {
            self.runtime.tracer.profiles.push(profile);
        }
        self.runtime.tracer.probe_enabled = true;
        self.runtime.tracer.probe_label = Some(probe_label.clone());
        self.trace_emit(RuntimeTraceEvent {
            event: "trace-probe-start".to_string(),
            trigger: Some(probe_label),
            notes: Some("extra probe events enabled for the active trace".to_string()),
            ..self.trace_event_base(0, self.cpu.eip)
        });
    }

    fn trace_probe_stop(&mut self) {
        if !self.runtime.tracer.enabled || !self.runtime.tracer.probe_enabled {
            return;
        }
        let probe_label = self.runtime.tracer.probe_label.clone();
        self.trace_emit(RuntimeTraceEvent {
            event: "trace-probe-stop".to_string(),
            trigger: probe_label,
            notes: Some("extra probe events disabled".to_string()),
            ..self.trace_event_base(0, self.cpu.eip)
        });
        self.runtime.tracer.probe_enabled = false;
        self.runtime.tracer.probe_label = None;
    }

    fn trace_value_probe_start(&mut self, config_json: &str) -> Result<()> {
        if !self.runtime.tracer.enabled {
            return Ok(());
        }
        let request: RuntimeValueProbeRequest = serde_json::from_str(config_json)
            .map_err(|err| PeError::Format(format!("invalid value probe config: {err}")))?;
        let label = sanitize_trace_id(request.label.as_deref().unwrap_or("value-probe"));
        let values = request
            .values
            .unwrap_or_default()
            .into_iter()
            .take(32)
            .collect::<Vec<_>>();
        if values.is_empty() {
            return Err(PeError::Format(
                "value probe requires at least one target value".to_string(),
            ));
        }
        let widths = request
            .widths
            .unwrap_or_else(|| vec![2, 4])
            .into_iter()
            .filter(|width| matches!(*width, 1 | 2 | 4))
            .collect::<Vec<_>>();
        if widths.is_empty() {
            return Err(PeError::Format(
                "value probe widths must contain 1, 2, or 4".to_string(),
            ));
        }
        let max_candidates = request.max_candidates.unwrap_or(4096).clamp(1, 50_000);
        let candidates = self.trace_value_probe_candidates(
            &values,
            &widths,
            request.include_scratch,
            request.include_stack,
            max_candidates,
        );
        let profile = format!("value-probe:{label}");
        if !self
            .runtime
            .tracer
            .profiles
            .iter()
            .any(|item| item == &profile)
        {
            self.runtime.tracer.profiles.push(profile);
        }
        let truncated = candidates.len() >= max_candidates;
        self.runtime.tracer.value_probe = Some(RuntimeValueProbe {
            label: label.clone(),
            values: values.clone(),
            candidates,
            scan_stride_steps: request.scan_stride_steps.unwrap_or(512).clamp(1, 65_536),
        });
        let candidate_count = self
            .runtime
            .tracer
            .value_probe
            .as_ref()
            .map(|probe| probe.candidates.len())
            .unwrap_or(0);
        let mut state = BTreeMap::new();
        state.insert(
            "values".to_string(),
            values
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
        state.insert(
            "widths".to_string(),
            widths
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
        state.insert("candidate_count".to_string(), candidate_count.to_string());
        state.insert(
            "include_scratch".to_string(),
            request.include_scratch.to_string(),
        );
        state.insert(
            "include_stack".to_string(),
            request.include_stack.to_string(),
        );
        self.trace_emit(RuntimeTraceEvent {
            event: "trace-value-probe-start".to_string(),
            trigger: Some(label),
            notes: Some(if truncated {
                format!("value probe candidate list reached max_candidates={max_candidates}")
            } else {
                "value probe enabled for the active trace".to_string()
            }),
            state,
            ..self.trace_event_base(0, self.cpu.eip)
        });
        Ok(())
    }

    fn trace_value_probe_stop(&mut self) {
        if !self.runtime.tracer.enabled || self.runtime.tracer.value_probe.is_none() {
            return;
        }
        let probe = self.runtime.tracer.value_probe.take();
        self.trace_emit(RuntimeTraceEvent {
            event: "trace-value-probe-stop".to_string(),
            trigger: probe.as_ref().map(|probe| probe.label.clone()),
            notes: Some("value probe disabled".to_string()),
            ..self.trace_event_base(0, self.cpu.eip)
        });
    }

    fn trace_stop(&mut self) {
        if !self.runtime.tracer.enabled {
            return;
        }
        self.trace_emit(RuntimeTraceEvent {
            event: "trace-stop".to_string(),
            notes: Some("manual stop".to_string()),
            ..self.trace_event_base(0, self.cpu.eip)
        });
        self.runtime.tracer.active = false;
        self.runtime.tracer.enabled = false;
        self.runtime.tracer.end_frame = Some(self.runtime.frame_counter);
    }

    fn trace_clear(&mut self) {
        self.runtime.tracer = RuntimeTracer::default();
    }

    fn trace_export(&self) -> RuntimeTraceExport {
        let events = if self.runtime.tracer.events.is_empty() {
            self.runtime
                .tracer
                .rolling
                .iter()
                .cloned()
                .collect::<Vec<_>>()
        } else {
            self.runtime.tracer.events.clone()
        };
        let start_frame = events
            .first()
            .map(|event| event.frame)
            .unwrap_or(self.runtime.frame_counter);
        let end_frame = events
            .last()
            .map(|event| event.frame)
            .unwrap_or(self.runtime.frame_counter);
        let jsonl = events
            .iter()
            .map(|event| {
                serde_json::to_string(event).unwrap_or_else(|err| {
                    format!("{{\"event\":\"serialization-error\",\"notes\":\"{err}\"}}")
                })
            })
            .collect::<Vec<_>>()
            .join("\n");
        RuntimeTraceExport {
            manifest: RuntimeTraceManifest {
                trace_id: self.runtime.tracer.trace_id.clone(),
                game: "program.exe".to_string(),
                profiles: self.runtime.tracer.profiles.clone(),
                start_frame,
                end_frame,
                trigger: self.runtime.tracer.trigger.clone(),
                event_count: events.len(),
                notes: "runtime tracer: function hooks, VM runner samples/transitions, watched memory/object writes, DirectDraw surface/resource labels, draw/text/api events".to_string(),
            },
            jsonl,
            events,
        }
    }

    fn trace_before_step(&mut self, step: usize) -> Option<RuntimeTraceStepSnapshot> {
        if !self.runtime.tracer.enabled {
            return None;
        }
        let pc = self.cpu.eip;
        self.trace_function_enter(step, pc);
        if !self.trace_should_watch_step(step, pc) {
            return None;
        }
        Some(RuntimeTraceStepSnapshot {
            step,
            pc,
            values: self.trace_watch_values(),
        })
    }

    fn trace_after_step(&mut self, snapshot: Option<RuntimeTraceStepSnapshot>) {
        let Some(snapshot) = snapshot else {
            return;
        };
        if !self.runtime.tracer.enabled {
            return;
        }
        let next_values = self.trace_watch_values();
        for (before, after) in snapshot.values.iter().zip(next_values.iter()) {
            if before.address != after.address
                || before.width != after.width
                || before.symbol != after.symbol
            {
                continue;
            }
            if before.bytes == after.bytes {
                continue;
            }
            let trigger = trace_trigger_for_symbol(&after.symbol, after.field);
            if let Some(trigger) = trigger {
                self.trace_trigger(trigger.to_string(), snapshot.step, snapshot.pc);
            }
            let event_name = if after.object.is_some() {
                "object-stream-change"
            } else {
                "mem-write"
            };
            self.trace_emit(RuntimeTraceEvent {
                event: event_name.to_string(),
                pc: Some(hex32(snapshot.pc)),
                address: Some(hex32(after.address)),
                symbol: Some(after.symbol.clone()),
                field: after.field.map(str::to_string),
                object: after.object.map(hex32),
                width: Some(after.width),
                old: Some(hex_bytes(&before.bytes)),
                new: Some(hex_bytes(&after.bytes)),
                ..self.trace_event_base(snapshot.step, snapshot.pc)
            });
        }
        self.trace_value_probe_after_step(snapshot.step, snapshot.pc);
    }

    fn trace_value_probe_after_step(&mut self, step: usize, pc: u32) {
        let Some(probe) = self.runtime.tracer.value_probe.as_ref() else {
            return;
        };
        if !step.is_multiple_of(probe.scan_stride_steps.max(1)) {
            return;
        }
        let Some(probe) = self.runtime.tracer.value_probe.as_ref() else {
            return;
        };
        let pending = probe
            .candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| {
                (
                    index,
                    candidate.address,
                    candidate.width,
                    candidate.initial,
                    candidate.last,
                    candidate.range.clone(),
                )
            })
            .collect::<Vec<_>>();
        let mut changes = Vec::new();
        for (index, address, width, initial, old, range) in pending {
            let Some(next_value) = self.trace_value_probe_read(address, width) else {
                continue;
            };
            if next_value == old {
                continue;
            }
            changes.push((index, address, width, initial, old, next_value, range));
        }
        let Some(probe) = self.runtime.tracer.value_probe.as_mut() else {
            return;
        };
        for (index, _, _, _, _, next_value, _) in &changes {
            if let Some(candidate) = probe.candidates.get_mut(*index) {
                candidate.last = *next_value;
            }
        }
        let Some(probe) = self.runtime.tracer.value_probe.as_ref() else {
            return;
        };
        let label = probe.label.clone();
        let target_values = probe
            .values
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        for (index, address, width, initial, old, new, range) in changes {
            let mut state = BTreeMap::new();
            state.insert("probe".to_string(), label.clone());
            state.insert("candidate_index".to_string(), index.to_string());
            state.insert("range".to_string(), range);
            state.insert("initial_decimal".to_string(), initial.to_string());
            state.insert("initial_hex".to_string(), hex32(initial));
            state.insert("old_decimal".to_string(), old.to_string());
            state.insert("old_hex".to_string(), hex32(old));
            state.insert("new_decimal".to_string(), new.to_string());
            state.insert("new_hex".to_string(), hex32(new));
            state.insert("target_values".to_string(), target_values.clone());
            self.append_trace_probe_context(&mut state);
            self.trace_emit(RuntimeTraceEvent {
                event: "probe-value-change".to_string(),
                pc: Some(hex32(pc)),
                address: Some(hex32(address)),
                symbol: Some(format!("value-probe:{label}")),
                width: Some(width),
                old: Some(old.to_string()),
                new: Some(new.to_string()),
                detail: Some(format!(
                    "{label} value candidate {} changed {old} -> {new}",
                    hex32(address)
                )),
                state,
                ..self.trace_event_base(step, pc)
            });
        }
    }

    fn trace_value_probe_candidates(
        &self,
        values: &[u32],
        widths: &[usize],
        include_scratch: bool,
        include_stack: bool,
        max_candidates: usize,
    ) -> Vec<RuntimeValueProbeCandidate> {
        let mut candidates = Vec::new();
        for (range_name, range_start, range_len) in
            self.trace_value_probe_ranges(include_scratch, include_stack)
        {
            let Ok(bytes) = self.image.read_slice_va(range_start, range_len as usize) else {
                continue;
            };
            for &width in widths {
                if bytes.len() < width {
                    continue;
                }
                for offset in 0..=bytes.len() - width {
                    let value = match width {
                        1 => u32::from(bytes[offset]),
                        2 => u32::from(u16::from_le_bytes([bytes[offset], bytes[offset + 1]])),
                        4 => u32::from_le_bytes([
                            bytes[offset],
                            bytes[offset + 1],
                            bytes[offset + 2],
                            bytes[offset + 3],
                        ]),
                        _ => continue,
                    };
                    if !values.contains(&value) {
                        continue;
                    }
                    candidates.push(RuntimeValueProbeCandidate {
                        address: range_start + offset as u32,
                        width,
                        initial: value,
                        last: value,
                        range: range_name.clone(),
                    });
                    if candidates.len() >= max_candidates {
                        return candidates;
                    }
                }
            }
        }
        candidates
    }

    fn trace_value_probe_ranges(
        &self,
        include_scratch: bool,
        include_stack: bool,
    ) -> Vec<(String, u32, u32)> {
        let mut ranges = Vec::new();
        let image_start = self.image.image_base.max(0x0045_0000);
        let image_end = self
            .image
            .image_base
            .saturating_add(self.image.size_of_image);
        if image_start < image_end {
            ranges.push((
                "image-data".to_string(),
                image_start,
                image_end.saturating_sub(image_start),
            ));
        }
        if include_scratch {
            let scratch_start = self.image.scratch_base();
            let scratch_end = self
                .runtime
                .next_scratch
                .min(scratch_start.saturating_add(self.image.scratch_size()));
            if scratch_start < scratch_end {
                ranges.push((
                    "scratch-used".to_string(),
                    scratch_start,
                    scratch_end.saturating_sub(scratch_start),
                ));
            }
        }
        if include_stack {
            ranges.push((
                "stack".to_string(),
                self.image.stack_base(),
                self.image.stack_size(),
            ));
        }
        ranges
    }

    fn trace_value_probe_read(&self, address: u32, width: usize) -> Option<u32> {
        match width {
            1 => self.image.read_u8_va(address).ok().map(u32::from),
            2 => self.image.read_u16_va(address).ok().map(u32::from),
            4 => self.image.read_u32_va(address).ok(),
            _ => None,
        }
    }

    fn trace_function_enter(&mut self, step: usize, pc: u32) {
        let Some(function) = TRACE_FUNCTIONS
            .iter()
            .find(|function| function.address == pc)
            .copied()
        else {
            return;
        };
        let return_va = self.image.read_u32_va(self.cpu.esp).ok();
        let args = (0..4)
            .filter_map(|index| {
                self.image
                    .read_u32_va(self.cpu.esp + 4 + index * 4)
                    .ok()
                    .map(hex32)
            })
            .collect::<Vec<_>>();
        self.trace_emit(RuntimeTraceEvent {
            event: "function-enter".to_string(),
            pc: Some(hex32(pc)),
            caller: return_va.map(hex32),
            function: Some(function.name.to_string()),
            args,
            ..self.trace_event_base(step, pc)
        });
        if matches!(pc, 0x0040_2321 | 0x0040_2360) {
            self.trace_vm_runner_sample(step, pc);
        }
        if matches!(
            function.name,
            "selectorByteWriter"
                | "selectedRootIndexedWriter"
                | "selectedRootExecutor"
                | "selectedRootDirectWriter"
        ) {
            self.trace_trigger("selected-root-call".to_string(), step, pc);
        }
    }

    fn trace_should_watch_step(&self, step: usize, pc: u32) -> bool {
        if TRACE_FUNCTIONS
            .iter()
            .any(|function| function.address == pc)
        {
            return true;
        }
        if TRACE_WATCH_PC_RANGES
            .iter()
            .any(|(start, end)| pc >= *start && pc < *end)
        {
            return true;
        }
        if let Some(probe) = &self.runtime.tracer.value_probe
            && step.is_multiple_of(probe.scan_stride_steps.max(1))
        {
            return true;
        }
        if self.runtime.tracer.active {
            return step.is_multiple_of(self.runtime.tracer.watch_stride_steps.max(1));
        }
        false
    }

    fn trace_vm_runner_sample(&mut self, step: usize, pc: u32) {
        let stack_object = self.image.read_u32_va(self.cpu.esp + 4).ok().unwrap_or(0);
        let object = if stack_object != 0 {
            stack_object
        } else {
            self.cpu.ecx
        };
        let stream = self
            .image
            .read_u32_va(object + 0x40)
            .ok()
            .filter(|value| *value != 0)
            .or_else(|| self.image.read_u32_va(object + 0xB0).ok())
            .unwrap_or(0);
        let opcode = self.image.read_u8_va(stream).ok();
        let raw = self
            .image
            .read_bytes_va(stream, 12)
            .ok()
            .map(|bytes| hex_bytes(&bytes));
        if let Some(previous) = self.runtime.tracer.last_vm_sample.clone()
            && previous.stream != 0
            && stream != 0
        {
            let mut state = self.trace_object_state(object);
            state.insert("previous_object".to_string(), hex32(previous.object));
            state.insert("next_object".to_string(), hex32(object));
            self.trace_emit(RuntimeTraceEvent {
                event: "vm-op-transition".to_string(),
                pc: Some(hex32(pc)),
                runner: Some(hex32(previous.runner)),
                object: (object != 0).then(|| hex32(object)),
                previous_stream: Some(hex32(previous.stream)),
                next_stream: Some(hex32(stream)),
                previous_opcode: previous.opcode.map(hex8),
                next_opcode: opcode.map(hex8),
                state,
                notes: Some("next VM runner entry".to_string()),
                ..self.trace_event_base(step, pc)
            });
        }
        self.trace_emit(RuntimeTraceEvent {
            event: "vm-op".to_string(),
            pc: Some(hex32(pc)),
            runner: Some(hex32(pc)),
            object: (object != 0).then(|| hex32(object)),
            stream: (stream != 0).then(|| hex32(stream)),
            opcode: opcode.map(hex8),
            raw,
            state: self.trace_object_state(object),
            notes: Some("VM runner entry stream sample".to_string()),
            ..self.trace_event_base(step, pc)
        });
        self.runtime.tracer.last_vm_sample = Some(RuntimeTraceVmSample {
            runner: pc,
            object,
            stream,
            opcode,
        });
    }

    fn trace_object_state(&self, object: u32) -> BTreeMap<String, String> {
        let mut state = BTreeMap::new();
        if object == 0 {
            return state;
        }
        for field in TRACE_OBJECT_FIELDS {
            let value = match field.width {
                1 => self
                    .image
                    .read_u8_va(object + field.offset)
                    .ok()
                    .map(u32::from),
                2 => self
                    .image
                    .read_u16_va(object + field.offset)
                    .ok()
                    .map(u32::from),
                4 => self.image.read_u32_va(object + field.offset).ok(),
                _ => None,
            };
            if let Some(value) = value {
                state.insert(field.name.to_string(), hex32(value));
            }
        }
        state
    }

    fn trace_watch_values(&self) -> Vec<RuntimeTraceWatchedValue> {
        let mut values = Vec::new();
        for watch in TRACE_ABSOLUTE_WATCHES {
            self.push_trace_watch_value(
                &mut values,
                watch.symbol,
                watch.address,
                watch.width,
                None,
                None,
            );
        }
        for &(prefix, base, count, width) in TRACE_TABLE_WATCHES {
            for index in 0..count {
                self.push_trace_watch_value(
                    &mut values,
                    &format!("{prefix}_{index}"),
                    base + (index * width) as u32,
                    width,
                    None,
                    None,
                );
            }
        }
        for index in 0..16u32 {
            let object = self
                .image
                .read_u32_va(0x0059_DD70 + index * 4)
                .ok()
                .unwrap_or(0);
            if object == 0 {
                continue;
            }
            for field in TRACE_OBJECT_FIELDS {
                self.push_trace_watch_value(
                    &mut values,
                    &format!("object_{index}_{}", field.name),
                    object + field.offset,
                    field.width,
                    Some(object),
                    Some(field.name),
                );
            }
        }
        values
    }

    fn push_trace_watch_value(
        &self,
        values: &mut Vec<RuntimeTraceWatchedValue>,
        symbol: &str,
        address: u32,
        width: usize,
        object: Option<u32>,
        field: Option<&'static str>,
    ) {
        let bytes = self.image.read_bytes_va(address, width).unwrap_or_default();
        values.push(RuntimeTraceWatchedValue {
            symbol: symbol.to_string(),
            address,
            width,
            bytes,
            object,
            field,
        });
    }

    fn trace_trigger(&mut self, trigger: String, step: usize, pc: u32) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let current_frame = self.runtime.frame_counter;
        if !self.runtime.tracer.active {
            self.runtime.tracer.active = true;
            self.runtime.tracer.trigger = Some(trigger.clone());
            self.runtime.tracer.start_frame = self
                .runtime
                .tracer
                .rolling
                .front()
                .map(|event| event.frame)
                .or(Some(current_frame));
            self.runtime.tracer.events = self.runtime.tracer.rolling.drain(..).collect();
        }
        if !self.runtime.tracer.manual_capture {
            let capture_until = current_frame.saturating_add(self.runtime.tracer.post_frames);
            self.runtime.tracer.capture_until_frame = Some(
                self.runtime
                    .tracer
                    .capture_until_frame
                    .unwrap_or(capture_until)
                    .max(capture_until),
            );
        }
        self.trace_emit(RuntimeTraceEvent {
            event: "trace-trigger".to_string(),
            pc: Some(hex32(pc)),
            trigger: Some(trigger),
            ..self.trace_event_base(step, pc)
        });
    }

    fn trace_emit(&mut self, mut event: RuntimeTraceEvent) {
        if !self.runtime.tracer.enabled {
            return;
        }
        event.seq = self.runtime.tracer.next_seq;
        self.runtime.tracer.next_seq = self.runtime.tracer.next_seq.saturating_add(1);
        let current_frame = self.runtime.frame_counter;
        if self
            .runtime
            .tracer
            .capture_until_frame
            .is_some_and(|until| current_frame > until)
        {
            self.runtime.tracer.active = false;
            self.runtime.tracer.end_frame = Some(current_frame);
        }
        if self.runtime.tracer.active {
            if self.runtime.tracer.events.len() < self.runtime.tracer.max_events {
                self.runtime.tracer.events.push(event);
            }
        } else {
            self.runtime.tracer.rolling.push_back(event);
            self.prune_trace_rolling();
        }
    }

    fn prune_trace_rolling(&mut self) {
        let min_frame = self
            .runtime
            .frame_counter
            .saturating_sub(self.runtime.tracer.pre_frames);
        while self
            .runtime
            .tracer
            .rolling
            .front()
            .is_some_and(|event| event.frame < min_frame)
        {
            self.runtime.tracer.rolling.pop_front();
        }
        while self.runtime.tracer.rolling.len() > 20_000 {
            self.runtime.tracer.rolling.pop_front();
        }
    }

    fn trace_event_base(&self, step: usize, pc: u32) -> RuntimeTraceEvent {
        RuntimeTraceEvent {
            seq: 0,
            frame: self.runtime.frame_counter,
            tick: self.runtime.tick_count,
            step,
            event: String::new(),
            pc: Some(hex32(pc)),
            caller: None,
            function: None,
            args: Vec::new(),
            runner: None,
            object: None,
            address: None,
            symbol: None,
            field: None,
            width: None,
            old: None,
            new: None,
            stream: None,
            previous_stream: None,
            next_stream: None,
            opcode: None,
            previous_opcode: None,
            next_opcode: None,
            dll: None,
            name: None,
            result: None,
            source: None,
            destination: None,
            surface_handle: None,
            returned_handle: None,
            source_label: None,
            destination_label: None,
            source_resource_name: None,
            destination_resource_name: None,
            source_surface_size: None,
            destination_surface_size: None,
            resource_name: None,
            resource_type: None,
            resource_slot: None,
            archive_offset: None,
            image_width: None,
            image_height: None,
            color_key: None,
            pixel_hash: None,
            palette_hash: None,
            byte_length: None,
            write_rect: None,
            rect: None,
            text: None,
            font: None,
            color: None,
            detail: None,
            state: BTreeMap::new(),
            raw: None,
            trigger: None,
            notes: None,
        }
    }

    fn sound_slot_debug_snapshots(&self) -> Vec<SoundSlotDebugSnapshot> {
        (0..SOUND_MANAGER_SLOT_COUNT)
            .filter_map(|index| {
                let slot = SOUND_MANAGER_SLOT_BASE + index * SOUND_MANAGER_SLOT_STRIDE;
                let object = self.image.read_u32_va(slot).unwrap_or(0);
                let active = self
                    .image
                    .read_u16_va(slot + SOUND_MANAGER_SLOT_ACTIVE)
                    .unwrap_or(0);
                if object == 0 && active == 0 {
                    return None;
                }
                Some(SoundSlotDebugSnapshot {
                    index,
                    object,
                    active,
                    sound_id: self
                        .image
                        .read_u16_va(slot + SOUND_MANAGER_SLOT_SOUND_ID)
                        .unwrap_or(0),
                    variant: self
                        .image
                        .read_u16_va(slot + SOUND_MANAGER_SLOT_VARIANT)
                        .unwrap_or(0),
                    sequence: self
                        .image
                        .read_u16_va(slot + SOUND_MANAGER_SLOT_SEQUENCE)
                        .unwrap_or(0),
                })
            })
            .collect()
    }

    fn seed_initial_input(&mut self) {
        let held_keys = self.options.held_keys.clone();
        for key in held_keys {
            self.set_virtual_key(key, true);
        }
    }

    fn apply_input_events(&mut self, step: usize) {
        while self.runtime.next_input_event < self.options.input_events.len()
            && self.options.input_events[self.runtime.next_input_event].step <= step
        {
            let event = self.options.input_events[self.runtime.next_input_event];
            self.runtime.next_input_event += 1;
            self.set_virtual_key(event.key, event.down);
            self.enqueue_key_message(event.key, event.down);
        }
    }

    fn set_virtual_key(&mut self, key: VirtualKey, down: bool) {
        let index = key.code() as usize;
        let was_down = self.runtime.keyboard_state[index] & 0x80 != 0;
        if down {
            self.runtime.keyboard_state[index] |= 0x80;
            self.runtime.async_key_pressed[index] = true;
        } else {
            self.runtime.keyboard_state[index] &= !0x80;
        }
        if was_down != down && self.runtime.tracer.enabled {
            self.trace_trigger(
                format!(
                    "input-edge-{}-{}",
                    key.label(),
                    if down { "down" } else { "up" }
                ),
                0,
                self.cpu.eip,
            );
            self.trace_emit(RuntimeTraceEvent {
                event: "input".to_string(),
                pc: Some(hex32(self.cpu.eip)),
                trigger: Some("input-edge".to_string()),
                notes: Some(format!(
                    "{} {}",
                    key.label(),
                    if down { "down" } else { "up" }
                )),
                ..self.trace_event_base(0, self.cpu.eip)
            });
        }
    }

    fn enqueue_key_message(&mut self, key: VirtualKey, down: bool) {
        self.enqueue_key_message_for_hwnd(self.primary_hwnd(), key, down);
    }

    fn enqueue_key_message_for_hwnd(&mut self, hwnd: u32, key: VirtualKey, down: bool) {
        let message = if down { WM_KEYDOWN } else { WM_KEYUP };
        let lparam = self.key_lparam(key, down);
        self.runtime.message_queue.push(VirtualMessage {
            hwnd,
            message,
            wparam: key.code() as u32,
            lparam,
            time: self.runtime.tick_count,
            pt_x: 0,
            pt_y: 0,
        });
    }

    fn enqueue_active_key_messages_for_hwnd(&mut self, hwnd: u32) {
        for &key in input::KNOWN_VIRTUAL_KEYS {
            if self.runtime.keyboard_state[key.code() as usize] & 0x80 != 0 {
                self.enqueue_key_message_for_hwnd(hwnd, key, true);
            }
        }
    }

    fn key_lparam(&self, key: VirtualKey, down: bool) -> u32 {
        let mut lparam = 1 | (key.scan_code() << 16);
        if !down {
            lparam |= 1 << 30;
            lparam |= 1 << 31;
        }
        lparam
    }

    fn primary_hwnd(&self) -> u32 {
        if self.runtime.active_hwnd != 0 {
            self.runtime.active_hwnd
        } else {
            self.runtime.windows.keys().next().copied().unwrap_or(0)
        }
    }

    fn ensure_timer_message(&mut self) {
        if !self.runtime.timer_message_enabled
            || self.runtime.tick_count == self.runtime.last_timer_message_tick
        {
            return;
        }
        let period = self.runtime.timer_period_ms.max(1);
        let elapsed = self
            .runtime
            .tick_count
            .wrapping_sub(self.runtime.last_timer_message_tick);
        if elapsed < period {
            return;
        }
        let elapsed_periods = (elapsed / period).max(1);
        let next_timer_tick = self
            .runtime
            .last_timer_message_tick
            .wrapping_add(elapsed_periods.saturating_mul(period));
        if self.runtime.message_queue.iter().any(|message| {
            message.message == self.runtime.timer_message_id
                && message.wparam == self.runtime.timer_message_wparam
        }) {
            self.runtime.last_timer_message_tick = next_timer_tick;
            return;
        }
        let hwnd = if self.runtime.timer_message_hwnd != 0 {
            self.runtime.timer_message_hwnd
        } else {
            self.primary_hwnd()
        };
        self.runtime.last_timer_message_tick = next_timer_tick;
        self.runtime.message_queue.push(VirtualMessage {
            hwnd,
            message: self.runtime.timer_message_id,
            wparam: self.runtime.timer_message_wparam,
            lparam: self.runtime.timer_message_lparam,
            time: next_timer_tick,
            pt_x: 0,
            pt_y: 0,
        });
    }

    fn prepare_deferred_call(&mut self, target: u32, return_va: u32, args: &[u32]) -> Result<()> {
        let byte_len = 4usize
            .checked_add(args.len().saturating_mul(4))
            .ok_or_else(|| PeError::Format("deferred call stack overflow".to_string()))?;
        let call_esp = self.cpu.esp.wrapping_sub(byte_len as u32);
        self.image.write_u32_va(call_esp, return_va)?;
        for (index, value) in args.iter().enumerate() {
            self.image
                .write_u32_va(call_esp + 4 + (index as u32) * 4, *value)?;
        }
        self.cpu.esp = call_esp;
        self.cpu.eip = target;
        Ok(())
    }

    fn window_proc_for_hwnd(&self, hwnd: u32) -> Option<u32> {
        self.runtime
            .windows
            .get(&hwnd)
            .map(|window| window.wnd_proc)
            .filter(|wnd_proc| *wnd_proc != 0)
    }

    fn active_key_summary(&self) -> String {
        input::active_key_summary(&self.runtime.keyboard_state)
    }

    fn sync_virtual_controller_state(&mut self) -> Result<()> {
        for &(offset, key) in input::CONTROLLER_KEY_MAPPINGS {
            let pressed = self.runtime.keyboard_state[key.code() as usize] & 0x80 != 0;
            self.image
                .write_u8_va(0x0055_B98C + offset as u32, if pressed { 0x80 } else { 0 })?;
        }
        Ok(())
    }

    fn write_virtual_message(&mut self, ptr: u32, message: VirtualMessage) -> Result<()> {
        if ptr == 0 {
            return Ok(());
        }
        self.image.write_u32_va(ptr, message.hwnd)?;
        self.image.write_u32_va(ptr + 4, message.message)?;
        self.image.write_u32_va(ptr + 8, message.wparam)?;
        self.image.write_u32_va(ptr + 12, message.lparam)?;
        self.image.write_u32_va(ptr + 16, message.time)?;
        self.image.write_u32_va(ptr + 20, message.pt_x)?;
        self.image.write_u32_va(ptr + 24, message.pt_y)?;
        Ok(())
    }

    fn message_matches(message: VirtualMessage, hwnd: u32, min: u32, max: u32) -> bool {
        let hwnd_matches = hwnd == 0 || message.hwnd == hwnd;
        let range_matches =
            (min == 0 && max == 0) || (message.message >= min && message.message <= max);
        hwnd_matches && range_matches
    }

    fn shim_peek_message(&mut self, args: &[u32], detail: &mut String) -> Result<u32> {
        self.ensure_timer_message();
        let target = args[0];
        let hwnd = args[1];
        let min = args[2];
        let max = args[3];
        let remove = args[4] & PM_REMOVE != 0;
        let position = self
            .runtime
            .message_queue
            .iter()
            .position(|message| Self::message_matches(*message, hwnd, min, max));
        let Some(position) = position else {
            *detail = "empty message queue".to_string();
            return Ok(0);
        };
        let message = if remove {
            self.runtime.message_queue.remove(position)
        } else {
            self.runtime.message_queue[position]
        };
        self.write_virtual_message(target, message)?;
        *detail = format!(
            "{} message 0x{:04X} wParam=0x{:08X} hwnd=0x{:08X} queue_len={}",
            if remove { "removed" } else { "peeked" },
            message.message,
            message.wparam,
            message.hwnd,
            self.runtime.message_queue.len()
        );
        Ok(1)
    }

    fn shim_get_message(&mut self, args: &[u32], detail: &mut String) -> Result<Option<u32>> {
        self.ensure_timer_message();
        let target = args[0];
        let hwnd = args[1];
        let min = args[2];
        let max = args[3];
        let position = self
            .runtime
            .message_queue
            .iter()
            .position(|message| Self::message_matches(*message, hwnd, min, max));
        let Some(position) = position else {
            *detail = "empty message queue; blocking virtual GetMessage".to_string();
            return Ok(None);
        };
        let message = self.runtime.message_queue.remove(position);
        self.write_virtual_message(target, message)?;
        *detail = format!(
            "got message 0x{:04X} wParam=0x{:08X} hwnd=0x{:08X} queue_len={}",
            message.message,
            message.wparam,
            message.hwnd,
            self.runtime.message_queue.len()
        );
        Ok(Some(if message.message == WM_QUIT { 0 } else { 1 }))
    }

    fn shim_translate_message(&mut self, args: &[u32], detail: &mut String) -> Result<u32> {
        let ptr = args[0];
        if ptr == 0 {
            *detail = "null MSG pointer".to_string();
            return Ok(0);
        }
        let hwnd = self.image.read_u32_va(ptr)?;
        let message = self.image.read_u32_va(ptr + 4)?;
        let wparam = self.image.read_u32_va(ptr + 8)?;
        if message == WM_KEYDOWN
            && let Some(char_code) = VirtualKey::from_code(wparam).and_then(VirtualKey::char_code)
        {
            self.runtime.message_queue.push(VirtualMessage {
                hwnd,
                message: WM_CHAR,
                wparam: char_code,
                lparam: self.image.read_u32_va(ptr + 12)?,
                time: self.runtime.tick_count,
                pt_x: 0,
                pt_y: 0,
            });
            *detail = format!("queued WM_CHAR 0x{char_code:02X}");
            return Ok(1);
        }
        *detail = format!("message 0x{message:04X} has no character translation");
        Ok(1)
    }

    fn shim_register_class(&mut self, args: &[u32], detail: &mut String) -> Result<u32> {
        let class = args[0];
        let wnd_proc = self.image.read_u32_va(class + 4)?;
        let class_name_ptr = self.image.read_u32_va(class + 36)?;
        let class_name = self.read_optional_string(class_name_ptr)?;
        if !class_name.is_empty() && wnd_proc != 0 {
            self.runtime
                .class_wnd_procs
                .insert(class_name.clone(), wnd_proc);
        }
        *detail = format!("registered window class {class_name:?} wnd_proc=0x{wnd_proc:08X}");
        Ok(1)
    }

    fn shim_post_message(&mut self, args: &[u32], detail: &mut String) -> Result<u32> {
        let hwnd = args[0];
        let message = args[1];
        let wparam = args[2];
        let lparam = args[3];
        self.runtime.message_queue.push(VirtualMessage {
            hwnd,
            message,
            wparam,
            lparam,
            time: self.runtime.tick_count,
            pt_x: 0,
            pt_y: 0,
        });
        *detail = format!(
            "queued message 0x{message:04X} wParam=0x{wparam:08X} hwnd=0x{hwnd:08X} queue_len={}",
            self.runtime.message_queue.len()
        );
        Ok(1)
    }

    fn deferred_window_proc_call(
        &mut self,
        hwnd: u32,
        message: u32,
        wparam: u32,
        lparam: u32,
        detail: &mut String,
    ) -> Option<DeferredCall> {
        let Some(wnd_proc) = self.window_proc_for_hwnd(hwnd) else {
            *detail = format!("no wnd_proc for hwnd=0x{hwnd:08X}, message=0x{message:04X}");
            return None;
        };
        *detail = format!(
            "dispatch message 0x{message:04X} to wnd_proc=0x{wnd_proc:08X} hwnd=0x{hwnd:08X}"
        );
        Some(DeferredCall {
            target: wnd_proc,
            args: vec![hwnd, message, wparam, lparam],
        })
    }

    fn shim_dispatch_message(
        &mut self,
        args: &[u32],
        detail: &mut String,
    ) -> Result<Option<DeferredCall>> {
        let ptr = args[0];
        if ptr == 0 {
            *detail = "null MSG pointer".to_string();
            return Ok(None);
        }
        let hwnd = self.image.read_u32_va(ptr)?;
        let message = self.image.read_u32_va(ptr + 4)?;
        let wparam = self.image.read_u32_va(ptr + 8)?;
        let lparam = self.image.read_u32_va(ptr + 12)?;
        if message == WM_TIMER && lparam != 0 {
            *detail = format!("dispatch WM_TIMER to timer proc=0x{lparam:08X} hwnd=0x{hwnd:08X}");
            return Ok(Some(DeferredCall {
                target: lparam,
                args: vec![hwnd, message, wparam, self.runtime.tick_count],
            }));
        }
        Ok(self.deferred_window_proc_call(hwnd, message, wparam, lparam, detail))
    }

    fn step(&mut self, step: usize) -> Result<StepResult> {
        self.apply_input_events(step);
        let eip = self.cpu.eip;
        let registers_before = self.cpu;
        if let Some(stub) = self.runtime.com_stubs.get(&eip).cloned() {
            return self.execute_com_stub(step, eip, registers_before, &stub);
        }
        if let Some(thunk) = self.image.import_by_stub_va(eip).cloned() {
            let return_va = self.image.read_u32_va(self.cpu.esp)?;
            let event = self.event(
                step,
                eip,
                0,
                format!("import stub => {}!{}", thunk.dll, thunk.name),
                registers_before,
                None,
            )?;
            let should_break = self
                .options
                .break_on_api
                .as_deref()
                .is_some_and(|api| api.eq_ignore_ascii_case(&thunk.name));
            if !self.options.continue_after_imports || should_break {
                return Ok(StepResult::ImportHit(
                    event,
                    ImportCall {
                        eip,
                        return_va,
                        thunk,
                    },
                ));
            }
            return match self.execute_api_shim(step, eip, return_va, &thunk)? {
                ApiShimResult::Handled => Ok(StepResult::Continue(event)),
                ApiShimResult::MessageWait {
                    step,
                    eip,
                    tick_count,
                } => Ok(StepResult::MessageWait {
                    step,
                    eip,
                    tick_count,
                }),
                ApiShimResult::Unsupported => Ok(StepResult::UnsupportedApi(UnsupportedApi {
                    step,
                    eip,
                    dll: thunk.dll,
                    name: thunk.name,
                    registers: self.cpu,
                })),
            };
        }
        if eip == MIDI_EVENT_PARSER_VA {
            return self.fast_midi_event_parser(step, eip, registers_before);
        }
        if eip == MIDI_VLQ_READER_VA {
            return self.fast_midi_vlq_reader(step, eip, registers_before);
        }
        if eip == MIDI_EVENT_SINK_VA {
            return self.fast_midi_event_sink(step, eip, registers_before);
        }
        if eip == 0x0042_7810 {
            return self.fast_resource_decompressor(step, eip, registers_before);
        }
        if eip == 0x0042_7A86 {
            return self.fast_literal_copy_loop(step, eip, registers_before);
        }
        if eip == 0x0041_93D5 {
            return self.fast_indexed_surface_decode(step, eip, registers_before);
        }
        if eip == 0x0041_94A6 {
            return self.fast_indexed_surface_copy_loop(step, eip, registers_before);
        }
        if eip == 0x0041_747B
            && let Some(result) = self.try_fast_object_draw(step, eip, registers_before)?
        {
            return Ok(result);
        }
        if eip == 0x0041_9C25
            && let Some(result) = self.try_fast_tile_group_blt(step, eip, registers_before)?
        {
            return Ok(result);
        }
        if eip == 0x0041_99A0
            && let Some(result) = self.try_fast_simple_sprite_blt(step, eip, registers_before)?
        {
            return Ok(result);
        }
        if eip == 0x0040_12C0 {
            return self.fast_palette_capture_target(step, eip, registers_before);
        }
        if eip == 0x0040_1344 {
            return self.fast_palette_restore_target(step, eip, registers_before);
        }
        if eip == 0x0040_13D2 {
            return self.fast_palette_copy_range(step, eip, registers_before);
        }
        if eip == 0x0040_146A {
            return self.fast_table_byte_ramp(step, eip, registers_before);
        }
        if eip == 0x0040_1518 {
            return self.fast_palette_ramp_to_rgb(step, eip, registers_before);
        }
        if eip == 0x0042_5403 {
            return self.fast_tile_flag_sweep(step, eip, registers_before);
        }
        if eip == 0x0042_35DF {
            return self.fast_archive_open(step, eip, registers_before);
        }
        if eip == 0x0042_370F {
            return self.fast_table_string_lookup(step, eip, registers_before);
        }
        let first = match self.image.read_u8_va(eip) {
            Ok(value) => value,
            Err(err) => {
                return Ok(StepResult::Unsupported(self.unsupported(
                    step,
                    eip,
                    format!("cannot fetch opcode: {err}"),
                )));
            }
        };
        let has_fs_prefix = first == 0x64;
        let has_operand16_prefix = first == 0x66;
        let has_rep_prefix = first == 0xF3;
        let has_repne_prefix = first == 0xF2;
        let has_repeat_prefix = has_rep_prefix || has_repne_prefix;
        let prefix_len = usize::from(has_fs_prefix || has_operand16_prefix || has_repeat_prefix);
        let op_eip = if has_fs_prefix || has_operand16_prefix || has_repeat_prefix {
            eip.wrapping_add(1)
        } else {
            eip
        };
        let opcode = self.image.read_u8_va(op_eip)?;

        match opcode {
            0xA4 if has_rep_prefix => {
                let count = self.cpu.ecx;
                for _ in 0..count {
                    let value = self.image.read_u8_va(self.cpu.esi)?;
                    self.image.write_u8_va(self.cpu.edi, value)?;
                    self.cpu.esi = self.cpu.esi.wrapping_add(1);
                    self.cpu.edi = self.cpu.edi.wrapping_add(1);
                }
                self.cpu.ecx = 0;
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2,
                    format!("rep movsb count={count}"),
                    registers_before,
                    None,
                )?))
            }
            0xA5 if has_rep_prefix => {
                let count = self.cpu.ecx;
                for _ in 0..count {
                    let value = self.image.read_u32_va(self.cpu.esi)?;
                    self.image.write_u32_va(self.cpu.edi, value)?;
                    self.cpu.esi = self.cpu.esi.wrapping_add(4);
                    self.cpu.edi = self.cpu.edi.wrapping_add(4);
                }
                self.cpu.ecx = 0;
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2,
                    format!("rep movsd count={count}"),
                    registers_before,
                    None,
                )?))
            }
            0xAB if has_rep_prefix => {
                let count = self.cpu.ecx;
                let value = self.cpu.eax;
                for _ in 0..count {
                    self.image.write_u32_va(self.cpu.edi, value)?;
                    self.cpu.edi = self.cpu.edi.wrapping_add(4);
                }
                self.cpu.ecx = 0;
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2,
                    format!("rep stosd count={count} value=0x{value:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0xAA if has_rep_prefix => {
                let count = self.cpu.ecx;
                let value = self.cpu.eax as u8;
                for _ in 0..count {
                    self.image.write_u8_va(self.cpu.edi, value)?;
                    self.cpu.edi = self.cpu.edi.wrapping_add(1);
                }
                self.cpu.ecx = 0;
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2,
                    format!("rep stosb count={count} value=0x{value:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0xA6 if has_repeat_prefix => {
                let count = self.cpu.ecx;
                let mut iterations = 0u32;
                while self.cpu.ecx != 0 {
                    let lhs = self.image.read_u8_va(self.cpu.esi)?;
                    let rhs = self.image.read_u8_va(self.cpu.edi)?;
                    let result = lhs.wrapping_sub(rhs);
                    self.set_sub_flags8(lhs, rhs, result);
                    if self.cpu.eflags & FLAG_DF != 0 {
                        self.cpu.esi = self.cpu.esi.wrapping_sub(1);
                        self.cpu.edi = self.cpu.edi.wrapping_sub(1);
                    } else {
                        self.cpu.esi = self.cpu.esi.wrapping_add(1);
                        self.cpu.edi = self.cpu.edi.wrapping_add(1);
                    }
                    self.cpu.ecx = self.cpu.ecx.wrapping_sub(1);
                    iterations = iterations.wrapping_add(1);
                    let equal = result == 0;
                    if (has_repne_prefix && equal) || (has_rep_prefix && !equal) {
                        break;
                    }
                }
                self.cpu.eip = eip + prefix_len as u32 + 1;
                let prefix = if has_repne_prefix { "repne" } else { "repe" };
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len + 1,
                    format!("{prefix} cmpsb count={count} iterations={iterations}"),
                    registers_before,
                    None,
                )?))
            }
            0xAE if has_repeat_prefix => {
                let count = self.cpu.ecx;
                let needle = self.cpu.eax as u8;
                let mut iterations = 0u32;
                while self.cpu.ecx != 0 {
                    let value = self.image.read_u8_va(self.cpu.edi)?;
                    let result = needle.wrapping_sub(value);
                    self.set_sub_flags8(needle, value, result);
                    self.cpu.edi = if self.cpu.eflags & FLAG_DF != 0 {
                        self.cpu.edi.wrapping_sub(1)
                    } else {
                        self.cpu.edi.wrapping_add(1)
                    };
                    self.cpu.ecx = self.cpu.ecx.wrapping_sub(1);
                    iterations = iterations.wrapping_add(1);
                    let equal = result == 0;
                    if (has_repne_prefix && equal) || (has_rep_prefix && !equal) {
                        break;
                    }
                }
                self.cpu.eip = eip + prefix_len as u32 + 1;
                let prefix = if has_repne_prefix { "repne" } else { "repe" };
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len + 1,
                    format!(
                        "{prefix} scasb count={count} iterations={iterations} al=0x{needle:02X}"
                    ),
                    registers_before,
                    None,
                )?))
            }
            0xA4 if !has_fs_prefix && !has_operand16_prefix && !has_repeat_prefix => {
                let value = self.image.read_u8_va(self.cpu.esi)?;
                self.image.write_u8_va(self.cpu.edi, value)?;
                self.cpu.esi = self.cpu.esi.wrapping_add(1);
                self.cpu.edi = self.cpu.edi.wrapping_add(1);
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1,
                    "movsb".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0xA5 if !has_fs_prefix && !has_operand16_prefix && !has_repeat_prefix => {
                let value = self.image.read_u32_va(self.cpu.esi)?;
                self.image.write_u32_va(self.cpu.edi, value)?;
                self.cpu.esi = self.cpu.esi.wrapping_add(4);
                self.cpu.edi = self.cpu.edi.wrapping_add(4);
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1,
                    "movsd".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0xAA if !has_fs_prefix && !has_operand16_prefix && !has_repeat_prefix => {
                let value = self.cpu.eax as u8;
                self.image.write_u8_va(self.cpu.edi, value)?;
                self.cpu.edi = self.cpu.edi.wrapping_add(1);
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1,
                    "stosb".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0xAB if !has_fs_prefix && !has_operand16_prefix && !has_repeat_prefix => {
                let value = self.cpu.eax;
                self.image.write_u32_va(self.cpu.edi, value)?;
                self.cpu.edi = self.cpu.edi.wrapping_add(4);
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1,
                    "stosd".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0xA6 if !has_fs_prefix && !has_operand16_prefix && !has_repeat_prefix => {
                let lhs = self.image.read_u8_va(self.cpu.esi)?;
                let rhs = self.image.read_u8_va(self.cpu.edi)?;
                let result = lhs.wrapping_sub(rhs);
                self.set_sub_flags8(lhs, rhs, result);
                if self.cpu.eflags & FLAG_DF != 0 {
                    self.cpu.esi = self.cpu.esi.wrapping_sub(1);
                    self.cpu.edi = self.cpu.edi.wrapping_sub(1);
                } else {
                    self.cpu.esi = self.cpu.esi.wrapping_add(1);
                    self.cpu.edi = self.cpu.edi.wrapping_add(1);
                }
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1,
                    format!("cmpsb lhs=0x{lhs:02X} rhs=0x{rhs:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0xAE if !has_fs_prefix && !has_operand16_prefix && !has_repeat_prefix => {
                let value = self.image.read_u8_va(self.cpu.edi)?;
                let needle = self.cpu.eax as u8;
                let result = needle.wrapping_sub(value);
                self.set_sub_flags8(needle, value, result);
                self.cpu.edi = if self.cpu.eflags & FLAG_DF != 0 {
                    self.cpu.edi.wrapping_sub(1)
                } else {
                    self.cpu.edi.wrapping_add(1)
                };
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1,
                    format!("scasb al=0x{needle:02X} value=0x{value:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0xAC if !has_fs_prefix && !has_operand16_prefix && !has_repeat_prefix => {
                let value = self.image.read_u8_va(self.cpu.esi)?;
                self.set_reg8(0, value)?;
                self.cpu.esi = self.cpu.esi.wrapping_add(1);
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1,
                    "lodsb".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0xAD if !has_fs_prefix && !has_operand16_prefix && !has_repeat_prefix => {
                self.cpu.eax = self.image.read_u32_va(self.cpu.esi)?;
                self.cpu.esi = self.cpu.esi.wrapping_add(4);
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1,
                    "lodsd".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0xA1 if has_operand16_prefix => {
                let addr = self.image.read_u32_va(op_eip + 1)?;
                let value = self.image.read_u16_va(addr)?;
                self.set_reg16(0, value)?;
                self.cpu.eip = eip + 6;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    6,
                    format!("mov ax, word ptr [0x{addr:08X}]"),
                    registers_before,
                    None,
                )?))
            }
            0xA3 if has_operand16_prefix => {
                let addr = self.image.read_u32_va(op_eip + 1)?;
                let value = self.get_reg16(0)?;
                self.image.write_bytes_va(addr, &value.to_le_bytes())?;
                self.cpu.eip = eip + 6;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    6,
                    format!("mov word ptr [0x{addr:08X}], ax"),
                    registers_before,
                    None,
                )?))
            }
            0x8B if has_operand16_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let value = self.read_rm16(&modrm)?;
                self.set_reg16(modrm.reg, value)?;
                self.cpu.eip = eip + 2 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2 + modrm.len,
                    "mov r16, r/m16".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0x89 if has_operand16_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let value = self.get_reg16(modrm.reg)?;
                self.write_rm16(&modrm, value)?;
                self.cpu.eip = eip + 2 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2 + modrm.len,
                    "mov r/m16, r16".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0xC7 if has_operand16_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                if modrm.reg != 0 {
                    return Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        "only mov r/m16, imm16 is implemented for opcode 66 C7".to_string(),
                    )));
                }
                let imm_off = op_eip + 1 + modrm.len as u32;
                let value = self.image.read_u16_va(imm_off)?;
                self.write_rm16(&modrm, value)?;
                self.cpu.eip = imm_off + 2;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2 + modrm.len + 2,
                    format!("mov r/m16, 0x{value:04X}"),
                    registers_before,
                    None,
                )?))
            }
            0xFF if has_operand16_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                if modrm.reg == 0 {
                    let old = self.read_rm16(&modrm)?;
                    let value = old.wrapping_add(1);
                    self.write_rm16(&modrm, value)?;
                    self.set_inc_flags16(old, value);
                    self.cpu.eip = eip + 2 + modrm.len as u32;
                    return Ok(StepResult::Continue(self.event(
                        step,
                        eip,
                        2 + modrm.len,
                        "inc r/m16".to_string(),
                        registers_before,
                        None,
                    )?));
                }
                if modrm.reg == 1 {
                    let old = self.read_rm16(&modrm)?;
                    let value = old.wrapping_sub(1);
                    self.write_rm16(&modrm, value)?;
                    self.set_dec_flags16(old, value);
                    self.cpu.eip = eip + 2 + modrm.len as u32;
                    return Ok(StepResult::Continue(self.event(
                        step,
                        eip,
                        2 + modrm.len,
                        "dec r/m16".to_string(),
                        registers_before,
                        None,
                    )?));
                }
                Ok(StepResult::Unsupported(self.unsupported(
                    step,
                    eip,
                    format!("opcode 66 FF /{} is not implemented", modrm.reg),
                )))
            }
            0xA1 if has_fs_prefix => {
                let addr = self.image.read_u32_va(op_eip + 1)?;
                if addr != 0 {
                    return Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        format!("unsupported fs absolute address 0x{addr:08X}"),
                    )));
                }
                self.cpu.eax = self.cpu.fs0;
                self.cpu.eip = eip + 6;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    6,
                    format!("mov eax, dword ptr fs:[0x{addr:08X}]"),
                    registers_before,
                    None,
                )?))
            }
            0xA3 if has_fs_prefix => {
                let addr = self.image.read_u32_va(op_eip + 1)?;
                if addr != 0 {
                    return Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        format!("unsupported fs absolute address 0x{addr:08X}"),
                    )));
                }
                self.cpu.fs0 = self.cpu.eax;
                self.cpu.eip = eip + 6;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    6,
                    format!("mov dword ptr fs:[0x{addr:08X}], eax"),
                    registers_before,
                    None,
                )?))
            }
            0x50..=0x57 if !has_fs_prefix => {
                let reg = Reg32::from_bits(opcode - 0x50)?;
                let value = self.get_reg(reg);
                let stack = self.push_u32(value, "push")?;
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1,
                    || format!("push {}", reg.name()),
                    registers_before,
                    stack,
                )?))
            }
            0x68 if !has_fs_prefix => {
                let value = self.image.read_u32_va(eip + 1)?;
                let stack = self.push_u32(value, "push")?;
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("push 0x{value:08X}"),
                    registers_before,
                    stack,
                )?))
            }
            0x58..=0x5F if !has_fs_prefix => {
                let reg = Reg32::from_bits(opcode - 0x58)?;
                let value = self.image.read_u32_va(self.cpu.esp)?;
                let esp_before = self.cpu.esp;
                self.cpu.esp = self.cpu.esp.wrapping_add(4);
                self.set_reg(reg, value);
                self.cpu.eip = eip + 1;
                let stack = if self.options.record_events {
                    Some(StackEffect {
                        action: "pop".to_string(),
                        value,
                        esp_before,
                        esp_after: self.cpu.esp,
                    })
                } else {
                    None
                };
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1,
                    || format!("pop {}", reg.name()),
                    registers_before,
                    stack,
                )?))
            }
            0x60 if !has_fs_prefix => {
                let original_esp = self.cpu.esp;
                for value in [
                    self.cpu.eax,
                    self.cpu.ecx,
                    self.cpu.edx,
                    self.cpu.ebx,
                    original_esp,
                    self.cpu.ebp,
                    self.cpu.esi,
                    self.cpu.edi,
                ] {
                    self.push_u32(value, "pushad")?;
                }
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1,
                    "pushad",
                    registers_before,
                    None,
                )?))
            }
            0x61 if !has_fs_prefix => {
                self.cpu.edi = self.image.read_u32_va(self.cpu.esp)?;
                self.cpu.esi = self.image.read_u32_va(self.cpu.esp + 4)?;
                self.cpu.ebp = self.image.read_u32_va(self.cpu.esp + 8)?;
                self.cpu.ebx = self.image.read_u32_va(self.cpu.esp + 16)?;
                self.cpu.edx = self.image.read_u32_va(self.cpu.esp + 20)?;
                self.cpu.ecx = self.image.read_u32_va(self.cpu.esp + 24)?;
                self.cpu.eax = self.image.read_u32_va(self.cpu.esp + 28)?;
                self.cpu.esp = self.cpu.esp.wrapping_add(32);
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1,
                    "popad",
                    registers_before,
                    None,
                )?))
            }
            0x9C if !has_fs_prefix => {
                let stack = self.push_u32(self.cpu.eflags, "pushfd")?;
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1,
                    "pushfd",
                    registers_before,
                    stack,
                )?))
            }
            0x9D if !has_fs_prefix => {
                let value = self.image.read_u32_va(self.cpu.esp)?;
                let esp_before = self.cpu.esp;
                self.cpu.esp = self.cpu.esp.wrapping_add(4);
                self.cpu.eflags = (value | 0x0000_0202) & !0x0000_8000;
                self.cpu.eip = eip + 1;
                let stack = if self.options.record_events {
                    Some(StackEffect {
                        action: "pop".to_string(),
                        value,
                        esp_before,
                        esp_after: self.cpu.esp,
                    })
                } else {
                    None
                };
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1,
                    "popfd",
                    registers_before,
                    stack,
                )?))
            }
            0x40..=0x47 if !has_fs_prefix => {
                let reg = Reg32::from_bits(opcode - 0x40)?;
                let old = self.get_reg(reg);
                let value = old.wrapping_add(1);
                self.set_reg(reg, value);
                self.set_inc_flags32(old, value);
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1,
                    || format!("inc {}", reg.name()),
                    registers_before,
                    None,
                )?))
            }
            0x48..=0x4F if !has_fs_prefix => {
                let reg = Reg32::from_bits(opcode - 0x48)?;
                let old = self.get_reg(reg);
                let value = old.wrapping_sub(1);
                self.set_reg(reg, value);
                self.set_dec_flags32(old, value);
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1,
                    || format!("dec {}", reg.name()),
                    registers_before,
                    None,
                )?))
            }
            0xB0..=0xB7 if !has_fs_prefix => {
                let reg = opcode - 0xB0;
                let value = self.image.read_u8_va(eip + 1)?;
                self.set_reg8(reg, value)?;
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    2,
                    || format!("mov {}, 0x{value:02X}", reg8_name(reg).unwrap()),
                    registers_before,
                    None,
                )?))
            }
            0xB8..=0xBF if !has_fs_prefix => {
                let reg = opcode - 0xB8;
                if has_operand16_prefix {
                    let value = self.image.read_u16_va(op_eip + 1)?;
                    self.set_reg16(reg, value)?;
                    self.cpu.eip = op_eip + 3;
                    Ok(StepResult::Continue(self.event_lazy(
                        step,
                        eip,
                        prefix_len + 3,
                        || format!("mov {}, 0x{value:04X}", reg16_name(reg).unwrap()),
                        registers_before,
                        None,
                    )?))
                } else {
                    let reg = Reg32::from_bits(reg)?;
                    let value = self.image.read_u32_va(op_eip + 1)?;
                    self.set_reg(reg, value);
                    self.cpu.eip = op_eip + 5;
                    Ok(StepResult::Continue(self.event_lazy(
                        step,
                        eip,
                        prefix_len + 5,
                        || format!("mov {}, 0x{value:08X}", reg.name()),
                        registers_before,
                        None,
                    )?))
                }
            }
            0xA0 if !has_fs_prefix => {
                let addr = self.image.read_u32_va(eip + 1)?;
                let value = self.image.read_u8_va(addr)?;
                self.set_reg8(0, value)?;
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("mov al, byte ptr [0x{addr:08X}]"),
                    registers_before,
                    None,
                )?))
            }
            0xA1 if !has_fs_prefix => {
                let addr = self.image.read_u32_va(eip + 1)?;
                self.cpu.eax = self.image.read_u32_va(addr)?;
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("mov eax, dword ptr [0x{addr:08X}]"),
                    registers_before,
                    None,
                )?))
            }
            0xA2 if !has_fs_prefix => {
                let addr = self.image.read_u32_va(eip + 1)?;
                self.image.write_u8_va(addr, self.cpu.eax as u8)?;
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("mov byte ptr [0x{addr:08X}], al"),
                    registers_before,
                    None,
                )?))
            }
            0xA3 if !has_fs_prefix => {
                let addr = self.image.read_u32_va(eip + 1)?;
                self.image.write_u32_va(addr, self.cpu.eax)?;
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("mov dword ptr [0x{addr:08X}], eax"),
                    registers_before,
                    None,
                )?))
            }
            0x6A if !has_fs_prefix => {
                let value = self.image.read_u8_va(eip + 1)? as i8 as i32 as u32;
                let stack = self.push_u32(value, "push")?;
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    2,
                    || format!("push 0x{value:08X}"),
                    registers_before,
                    stack,
                )?))
            }
            0x8D if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let dst = Reg32::from_bits(modrm.reg)?;
                let addr = self.effective_address(&modrm)?;
                self.set_reg(dst, addr);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1 + modrm.len,
                    || format!("lea {}, [0x{addr:08X}]", dst.name()),
                    registers_before,
                    None,
                )?))
            }
            0x8B if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let dst = Reg32::from_bits(modrm.reg)?;
                let value = self.read_rm32(&modrm)?;
                self.set_reg(dst, value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1 + modrm.len,
                    || format!("mov {}, r/m32", dst.name()),
                    registers_before,
                    None,
                )?))
            }
            0x8A if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let value = self.read_rm8(&modrm)?;
                self.set_reg8(modrm.reg, value)?;
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "mov r8, r/m8",
                    registers_before,
                    None,
                )?))
            }
            0x89 => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let src = Reg32::from_bits(modrm.reg)?;
                let value = self.get_reg(src);
                if has_fs_prefix {
                    if modrm.mod_bits != 0 || modrm.rm != 5 || modrm.disp != 0 {
                        return Ok(StepResult::Unsupported(self.unsupported(
                            step,
                            eip,
                            "only mov fs:[0], r32 is implemented".to_string(),
                        )));
                    }
                    self.cpu.fs0 = value;
                    self.cpu.eip = eip + 1 + 1 + modrm.len as u32;
                    return Ok(StepResult::Continue(self.event_lazy(
                        step,
                        eip,
                        1 + 1 + modrm.len,
                        || format!("mov dword ptr fs:[0x{:08X}], {}", modrm.disp, src.name()),
                        registers_before,
                        None,
                    )?));
                }

                if modrm.mod_bits == 3 {
                    let dst = Reg32::from_bits(modrm.rm)?;
                    self.set_reg(dst, value);
                    self.cpu.eip = eip + 1 + modrm.len as u32;
                    return Ok(StepResult::Continue(self.event_lazy(
                        step,
                        eip,
                        1 + modrm.len,
                        || format!("mov {}, {}", dst.name(), src.name()),
                        registers_before,
                        None,
                    )?));
                }

                self.write_rm32(&modrm, value)?;
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1 + modrm.len,
                    || format!("mov r/m32, {}", src.name()),
                    registers_before,
                    None,
                )?))
            }
            0x88 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let value = self.get_reg8(modrm.reg)?;
                self.write_rm8(&modrm, value)?;
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "mov r/m8, r8",
                    registers_before,
                    None,
                )?))
            }
            0x86 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let left = self.read_rm8(&modrm)?;
                let right = self.get_reg8(modrm.reg)?;
                self.write_rm8(&modrm, right)?;
                self.set_reg8(modrm.reg, left)?;
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len,
                    "xchg r/m8, r8".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0x87 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let left = self.read_rm32(&modrm)?;
                let reg = Reg32::from_bits(modrm.reg)?;
                let right = self.get_reg(reg);
                self.write_rm32(&modrm, right)?;
                self.set_reg(reg, left);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len,
                    format!("xchg r/m32, {}", reg.name()),
                    registers_before,
                    None,
                )?))
            }
            0x8F if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                if modrm.reg != 0 {
                    return Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        format!("opcode 8F /{} is not implemented", modrm.reg),
                    )));
                }
                let value = self.image.read_u32_va(self.cpu.esp)?;
                let esp_before = self.cpu.esp;
                self.cpu.esp = self.cpu.esp.wrapping_add(4);
                self.write_rm32(&modrm, value)?;
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len,
                    "pop r/m32".to_string(),
                    registers_before,
                    Some(StackEffect {
                        action: "pop".to_string(),
                        value,
                        esp_before,
                        esp_after: self.cpu.esp,
                    }),
                )?))
            }
            0x90..=0x97 if !has_fs_prefix => {
                if opcode != 0x90 {
                    let reg = Reg32::from_bits(opcode - 0x90)?;
                    let value = self.get_reg(reg);
                    self.set_reg(reg, self.cpu.eax);
                    self.cpu.eax = value;
                }
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1,
                    if opcode == 0x90 {
                        "nop".to_string()
                    } else {
                        format!("xchg eax, {}", Reg32::from_bits(opcode - 0x90)?.name())
                    },
                    registers_before,
                    None,
                )?))
            }
            0x98 if !has_fs_prefix => {
                if has_operand16_prefix {
                    let value = self.get_reg8(0)? as i8 as i16 as u16;
                    self.set_reg16(0, value)?;
                } else {
                    self.cpu.eax = self.get_reg16(0)? as i16 as i32 as u32;
                }
                self.cpu.eip = eip + 1 + prefix_len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + prefix_len,
                    if has_operand16_prefix {
                        "cbw".to_string()
                    } else {
                        "cwde".to_string()
                    },
                    registers_before,
                    None,
                )?))
            }
            0x99 if !has_fs_prefix => {
                if has_operand16_prefix {
                    let sign = if self.get_reg16(0)? & 0x8000 != 0 {
                        0xffff
                    } else {
                        0
                    };
                    self.set_reg16(2, sign)?;
                } else {
                    self.cpu.edx = if (self.cpu.eax & 0x8000_0000) != 0 {
                        u32::MAX
                    } else {
                        0
                    };
                }
                self.cpu.eip = eip + 1 + prefix_len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + prefix_len,
                    if has_operand16_prefix {
                        "cwd".to_string()
                    } else {
                        "cdq".to_string()
                    },
                    registers_before,
                    None,
                )?))
            }
            0xC6 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                if modrm.reg != 0 {
                    return Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        "only mov r/m8, imm8 is implemented for opcode C6".to_string(),
                    )));
                }
                let imm_off = eip + 1 + modrm.len as u32;
                let value = self.image.read_u8_va(imm_off)?;
                self.write_rm8(&modrm, value)?;
                self.cpu.eip = imm_off + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len + 1,
                    format!("mov r/m8, 0x{value:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0xC7 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                if modrm.reg != 0 {
                    return Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        "only mov r/m32, imm32 is implemented for opcode C7".to_string(),
                    )));
                }
                let imm_off = eip + 1 + modrm.len as u32;
                let value = self.image.read_u32_va(imm_off)?;
                self.write_rm32(&modrm, value)?;
                self.cpu.eip = imm_off + 4;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len + 4,
                    format!("mov r/m32, 0x{value:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0x83 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let imm_off = eip + 1 + modrm.len as u32;
                let imm = self.image.read_u8_va(imm_off)? as i8 as i32 as u32;
                let old = self.read_rm32(&modrm)?;
                let detail = match modrm.reg {
                    0 => {
                        let value = old.wrapping_add(imm);
                        self.write_rm32(&modrm, value)?;
                        self.set_add_flags32(old, imm, value);
                        "add r/m32, imm8".to_string()
                    }
                    1 => {
                        let value = old | imm;
                        self.write_rm32(&modrm, value)?;
                        self.set_logic_flags32(value);
                        "or r/m32, imm8".to_string()
                    }
                    2 => {
                        let carry = u32::from(self.cpu.eflags & FLAG_CF != 0);
                        let value = old.wrapping_add(imm).wrapping_add(carry);
                        self.write_rm32(&modrm, value)?;
                        self.set_adc_flags32(old, imm, carry, value);
                        "adc r/m32, imm8".to_string()
                    }
                    3 => {
                        let borrow = u32::from(self.cpu.eflags & FLAG_CF != 0);
                        let value = old.wrapping_sub(imm).wrapping_sub(borrow);
                        self.write_rm32(&modrm, value)?;
                        self.set_sbb_flags32(old, imm, borrow, value);
                        "sbb r/m32, imm8".to_string()
                    }
                    4 => {
                        let value = old & imm;
                        self.write_rm32(&modrm, value)?;
                        self.set_logic_flags32(value);
                        "and r/m32, imm8".to_string()
                    }
                    5 => {
                        let value = old.wrapping_sub(imm);
                        self.write_rm32(&modrm, value)?;
                        self.set_sub_flags32(old, imm, value);
                        "sub r/m32, imm8".to_string()
                    }
                    6 => {
                        let value = old ^ imm;
                        self.write_rm32(&modrm, value)?;
                        self.set_logic_flags32(value);
                        "xor r/m32, imm8".to_string()
                    }
                    7 => {
                        let value = old.wrapping_sub(imm);
                        self.set_sub_flags32(old, imm, value);
                        "cmp r/m32, imm8".to_string()
                    }
                    _ => {
                        return Ok(StepResult::Unsupported(self.unsupported(
                            step,
                            eip,
                            format!("opcode 83 /{} is not implemented", modrm.reg),
                        )));
                    }
                };
                self.cpu.eip = imm_off + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len + 1,
                    format!("{detail} imm=0x{imm:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0x81 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let imm_off = eip + 1 + modrm.len as u32;
                let imm = self.image.read_u32_va(imm_off)?;
                let old = self.read_rm32(&modrm)?;
                let _value = match modrm.reg {
                    0 => {
                        let value = old.wrapping_add(imm);
                        self.write_rm32(&modrm, value)?;
                        self.set_add_flags32(old, imm, value);
                        value
                    }
                    1 => {
                        let value = old | imm;
                        self.write_rm32(&modrm, value)?;
                        self.set_logic_flags32(value);
                        value
                    }
                    2 => {
                        let carry = u32::from(self.cpu.eflags & FLAG_CF != 0);
                        let value = old.wrapping_add(imm).wrapping_add(carry);
                        self.write_rm32(&modrm, value)?;
                        self.set_adc_flags32(old, imm, carry, value);
                        value
                    }
                    3 => {
                        let borrow = u32::from(self.cpu.eflags & FLAG_CF != 0);
                        let value = old.wrapping_sub(imm).wrapping_sub(borrow);
                        self.write_rm32(&modrm, value)?;
                        self.set_sbb_flags32(old, imm, borrow, value);
                        value
                    }
                    4 => {
                        let value = old & imm;
                        self.write_rm32(&modrm, value)?;
                        self.set_logic_flags32(value);
                        value
                    }
                    5 => {
                        let value = old.wrapping_sub(imm);
                        self.write_rm32(&modrm, value)?;
                        self.set_sub_flags32(old, imm, value);
                        value
                    }
                    6 => {
                        let value = old ^ imm;
                        self.write_rm32(&modrm, value)?;
                        self.set_logic_flags32(value);
                        value
                    }
                    7 => {
                        let value = old.wrapping_sub(imm);
                        self.set_sub_flags32(old, imm, value);
                        value
                    }
                    _ => {
                        return Ok(StepResult::Unsupported(self.unsupported(
                            step,
                            eip,
                            format!("opcode 81 /{} is not implemented", modrm.reg),
                        )));
                    }
                };
                self.cpu.eip = imm_off + 4;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len + 4,
                    format!("opcode 81 /{}, 0x{imm:08X}", modrm.reg),
                    registers_before,
                    None,
                )?))
            }
            0x80 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let imm_off = eip + 1 + modrm.len as u32;
                let imm = self.image.read_u8_va(imm_off)?;
                let old = self.read_rm8(&modrm)?;
                let _value = match modrm.reg {
                    0 => {
                        let value = old.wrapping_add(imm);
                        self.write_rm8(&modrm, value)?;
                        self.set_add_flags8(old, imm, value);
                        value
                    }
                    1 => {
                        let value = old | imm;
                        self.write_rm8(&modrm, value)?;
                        self.set_logic_flags8(value);
                        value
                    }
                    2 => {
                        let carry = u8::from(self.cpu.eflags & FLAG_CF != 0);
                        let value = old.wrapping_add(imm).wrapping_add(carry);
                        self.write_rm8(&modrm, value)?;
                        self.set_adc_flags8(old, imm, carry, value);
                        value
                    }
                    3 => {
                        let borrow = u8::from(self.cpu.eflags & FLAG_CF != 0);
                        let value = old.wrapping_sub(imm).wrapping_sub(borrow);
                        self.write_rm8(&modrm, value)?;
                        self.set_sbb_flags8(old, imm, borrow, value);
                        value
                    }
                    4 => {
                        let value = old & imm;
                        self.write_rm8(&modrm, value)?;
                        self.set_logic_flags8(value);
                        value
                    }
                    5 => {
                        let value = old.wrapping_sub(imm);
                        self.write_rm8(&modrm, value)?;
                        self.set_sub_flags8(old, imm, value);
                        value
                    }
                    6 => {
                        let value = old ^ imm;
                        self.write_rm8(&modrm, value)?;
                        self.set_logic_flags8(value);
                        value
                    }
                    7 => {
                        let value = old.wrapping_sub(imm);
                        self.set_sub_flags8(old, imm, value);
                        value
                    }
                    _ => {
                        return Ok(StepResult::Unsupported(self.unsupported(
                            step,
                            eip,
                            format!("opcode 80 /{} is not implemented", modrm.reg),
                        )));
                    }
                };
                self.cpu.eip = imm_off + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len + 1,
                    format!("opcode 80 /{}, 0x{imm:02X}", modrm.reg),
                    registers_before,
                    None,
                )?))
            }
            0x30 if !has_fs_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let value = self.read_rm8(&modrm)? ^ self.get_reg8(modrm.reg)?;
                self.write_rm8(&modrm, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = op_eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len + 1 + modrm.len,
                    "xor r/m8, r8".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0x31 if !has_fs_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let detail = if has_operand16_prefix {
                    let value = self.read_rm16(&modrm)? ^ self.get_reg16(modrm.reg)?;
                    self.write_rm16(&modrm, value)?;
                    self.set_logic_flags16(value);
                    "xor r/m16, r16".to_string()
                } else {
                    let value =
                        self.read_rm32(&modrm)? ^ self.get_reg(Reg32::from_bits(modrm.reg)?);
                    self.write_rm32(&modrm, value)?;
                    self.set_logic_flags32(value);
                    "xor r/m32, r32".to_string()
                };
                self.cpu.eip = op_eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len + 1 + modrm.len,
                    detail,
                    registers_before,
                    None,
                )?))
            }
            0x32 if !has_fs_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let value = self.get_reg8(modrm.reg)? ^ self.read_rm8(&modrm)?;
                self.set_reg8(modrm.reg, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = op_eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len + 1 + modrm.len,
                    format!("xor {}, r/m8", reg8_name(modrm.reg)?),
                    registers_before,
                    None,
                )?))
            }
            0x33 if !has_fs_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let detail = if has_operand16_prefix {
                    let value = self.get_reg16(modrm.reg)? ^ self.read_rm16(&modrm)?;
                    self.set_reg16(modrm.reg, value)?;
                    self.set_logic_flags16(value);
                    format!("xor {}, r/m16", reg16_name(modrm.reg)?)
                } else {
                    let dst = Reg32::from_bits(modrm.reg)?;
                    let value = self.get_reg(dst) ^ self.read_rm32(&modrm)?;
                    self.set_reg(dst, value);
                    self.set_logic_flags32(value);
                    format!("xor {}, r/m32", dst.name())
                };
                self.cpu.eip = op_eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len + 1 + modrm.len,
                    detail,
                    registers_before,
                    None,
                )?))
            }
            0x69 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let imm_off = eip + 1 + modrm.len as u32;
                let imm = self.image.read_u32_va(imm_off)? as i32;
                let dst = Reg32::from_bits(modrm.reg)?;
                let value = (self.read_rm32(&modrm)? as i32).wrapping_mul(imm) as u32;
                self.set_reg(dst, value);
                self.set_logic_flags32(value);
                self.cpu.eip = imm_off + 4;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len + 4,
                    format!("imul {}, r/m32, 0x{:08X}", dst.name(), imm as u32),
                    registers_before,
                    None,
                )?))
            }
            0x6B if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let imm_off = eip + 1 + modrm.len as u32;
                let imm = self.image.read_u8_va(imm_off)? as i8 as i32;
                let dst = Reg32::from_bits(modrm.reg)?;
                let value = (self.read_rm32(&modrm)? as i32).wrapping_mul(imm) as u32;
                self.set_reg(dst, value);
                self.set_logic_flags32(value);
                self.cpu.eip = imm_off + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len + 1,
                    format!("imul {}, r/m32, 0x{:02X}", dst.name(), imm as u8),
                    registers_before,
                    None,
                )?))
            }
            0x00 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.read_rm8(&modrm)?;
                let rhs = self.get_reg8(modrm.reg)?;
                let value = lhs.wrapping_add(rhs);
                self.write_rm8(&modrm, value)?;
                self.set_add_flags8(lhs, rhs, value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len,
                    "add r/m8, r8".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0x02 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.get_reg8(modrm.reg)?;
                let rhs = self.read_rm8(&modrm)?;
                let value = lhs.wrapping_add(rhs);
                self.set_reg8(modrm.reg, value)?;
                self.set_add_flags8(lhs, rhs, value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len,
                    format!("add {}, r/m8", reg8_name(modrm.reg)?),
                    registers_before,
                    None,
                )?))
            }
            0x04 if !has_fs_prefix => {
                let imm = self.image.read_u8_va(eip + 1)?;
                let lhs = self.get_reg8(0)?;
                let value = lhs.wrapping_add(imm);
                self.set_reg8(0, value)?;
                self.set_add_flags8(lhs, imm, value);
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2,
                    format!("add al, 0x{imm:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0x08 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let value = self.read_rm8(&modrm)? | self.get_reg8(modrm.reg)?;
                self.write_rm8(&modrm, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len,
                    "or r/m8, r8".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0x0C if !has_fs_prefix => {
                let imm = self.image.read_u8_va(eip + 1)?;
                let value = self.get_reg8(0)? | imm;
                self.set_reg8(0, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2,
                    format!("or al, 0x{imm:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0x20 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let value = self.read_rm8(&modrm)? & self.get_reg8(modrm.reg)?;
                self.write_rm8(&modrm, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len,
                    "and r/m8, r8".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0x22 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let value = self.get_reg8(modrm.reg)? & self.read_rm8(&modrm)?;
                self.set_reg8(modrm.reg, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len,
                    format!("and {}, r/m8", reg8_name(modrm.reg)?),
                    registers_before,
                    None,
                )?))
            }
            0x28 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.read_rm8(&modrm)?;
                let rhs = self.get_reg8(modrm.reg)?;
                let value = lhs.wrapping_sub(rhs);
                self.write_rm8(&modrm, value)?;
                self.set_sub_flags8(lhs, rhs, value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len,
                    "sub r/m8, r8".to_string(),
                    registers_before,
                    None,
                )?))
            }
            0x2A if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.get_reg8(modrm.reg)?;
                let rhs = self.read_rm8(&modrm)?;
                let value = lhs.wrapping_sub(rhs);
                self.set_reg8(modrm.reg, value)?;
                self.set_sub_flags8(lhs, rhs, value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    1 + modrm.len,
                    format!("sub {}, r/m8", reg8_name(modrm.reg)?),
                    registers_before,
                    None,
                )?))
            }
            0x2C if !has_fs_prefix => {
                let imm = self.image.read_u8_va(eip + 1)?;
                let lhs = self.get_reg8(0)?;
                self.set_sub_flags8(lhs, imm, lhs.wrapping_sub(imm));
                self.set_reg8(0, lhs.wrapping_sub(imm))?;
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2,
                    format!("sub al, 0x{imm:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0x2D if !has_fs_prefix => {
                let imm = self.image.read_u32_va(eip + 1)?;
                let lhs = self.cpu.eax;
                self.cpu.eax = lhs.wrapping_sub(imm);
                self.set_sub_flags32(lhs, imm, self.cpu.eax);
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    5,
                    format!("sub eax, 0x{imm:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0x34 if !has_fs_prefix => {
                let imm = self.image.read_u8_va(eip + 1)?;
                let value = self.get_reg8(0)? ^ imm;
                self.set_reg8(0, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    2,
                    format!("xor al, 0x{imm:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0x35 if !has_fs_prefix => {
                let imm = self.image.read_u32_va(eip + 1)?;
                self.cpu.eax ^= imm;
                self.set_logic_flags32(self.cpu.eax);
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("xor eax, 0x{imm:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0x38 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.read_rm8(&modrm)?;
                let rhs = self.get_reg8(modrm.reg)?;
                self.set_sub_flags8(lhs, rhs, lhs.wrapping_sub(rhs));
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "cmp r/m8, r8",
                    registers_before,
                    None,
                )?))
            }
            0x3A if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.get_reg8(modrm.reg)?;
                let rhs = self.read_rm8(&modrm)?;
                self.set_sub_flags8(lhs, rhs, lhs.wrapping_sub(rhs));
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1 + modrm.len,
                    || format!("cmp {}, r/m8", reg8_name(modrm.reg).unwrap()),
                    registers_before,
                    None,
                )?))
            }
            0x03 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let dst = Reg32::from_bits(modrm.reg)?;
                let lhs = self.get_reg(dst);
                let rhs = self.read_rm32(&modrm)?;
                let value = lhs.wrapping_add(rhs);
                self.set_reg(dst, value);
                self.set_add_flags32(lhs, rhs, value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1 + modrm.len,
                    || format!("add {}, r/m32", dst.name()),
                    registers_before,
                    None,
                )?))
            }
            0x01 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.read_rm32(&modrm)?;
                let rhs = self.get_reg(Reg32::from_bits(modrm.reg)?);
                let value = lhs.wrapping_add(rhs);
                self.write_rm32(&modrm, value)?;
                self.set_add_flags32(lhs, rhs, value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "add r/m32, r32",
                    registers_before,
                    None,
                )?))
            }
            0x09 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let value = self.read_rm32(&modrm)? | self.get_reg(Reg32::from_bits(modrm.reg)?);
                self.write_rm32(&modrm, value)?;
                self.set_logic_flags32(value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "or r/m32, r32",
                    registers_before,
                    None,
                )?))
            }
            0x0A if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let value = self.get_reg8(modrm.reg)? | self.read_rm8(&modrm)?;
                self.set_reg8(modrm.reg, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1 + modrm.len,
                    || format!("or {}, r/m8", reg8_name(modrm.reg).unwrap()),
                    registers_before,
                    None,
                )?))
            }
            0x0B if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let dst = Reg32::from_bits(modrm.reg)?;
                let value = self.get_reg(dst) | self.read_rm32(&modrm)?;
                self.set_reg(dst, value);
                self.set_logic_flags32(value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1 + modrm.len,
                    || format!("or {}, r/m32", dst.name()),
                    registers_before,
                    None,
                )?))
            }
            0x0D if !has_fs_prefix => {
                let imm = self.image.read_u32_va(eip + 1)?;
                self.cpu.eax |= imm;
                self.set_logic_flags32(self.cpu.eax);
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("or eax, 0x{imm:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0x1B if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let dst = Reg32::from_bits(modrm.reg)?;
                let lhs = self.get_reg(dst);
                let rhs = self.read_rm32(&modrm)?;
                let borrow = u32::from(self.cpu.eflags & FLAG_CF != 0);
                let value = lhs.wrapping_sub(rhs).wrapping_sub(borrow);
                self.set_reg(dst, value);
                self.set_sbb_flags32(lhs, rhs, borrow, value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1 + modrm.len,
                    || format!("sbb {}, r/m32", dst.name()),
                    registers_before,
                    None,
                )?))
            }
            0x29 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.read_rm32(&modrm)?;
                let rhs = self.get_reg(Reg32::from_bits(modrm.reg)?);
                let value = lhs.wrapping_sub(rhs);
                self.write_rm32(&modrm, value)?;
                self.set_sub_flags32(lhs, rhs, value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "sub r/m32, r32",
                    registers_before,
                    None,
                )?))
            }
            0x2B if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let dst = Reg32::from_bits(modrm.reg)?;
                let lhs = self.get_reg(dst);
                let rhs = self.read_rm32(&modrm)?;
                let value = lhs.wrapping_sub(rhs);
                self.set_reg(dst, value);
                self.set_sub_flags32(lhs, rhs, value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1 + modrm.len,
                    || format!("sub {}, r/m32", dst.name()),
                    registers_before,
                    None,
                )?))
            }
            0x24 if !has_fs_prefix => {
                let imm = self.image.read_u8_va(eip + 1)?;
                let value = self.get_reg8(0)? & imm;
                self.set_reg8(0, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    2,
                    || format!("and al, 0x{imm:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0x25 if !has_fs_prefix => {
                let imm = self.image.read_u32_va(eip + 1)?;
                self.cpu.eax &= imm;
                self.set_logic_flags32(self.cpu.eax);
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("and eax, 0x{imm:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0x21 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let rhs = self.get_reg(Reg32::from_bits(modrm.reg)?);
                let value = self.read_rm32(&modrm)? & rhs;
                self.write_rm32(&modrm, value)?;
                self.set_logic_flags32(value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "and r/m32, r32",
                    registers_before,
                    None,
                )?))
            }
            0x23 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let dst = Reg32::from_bits(modrm.reg)?;
                let value = self.get_reg(dst) & self.read_rm32(&modrm)?;
                self.set_reg(dst, value);
                self.set_logic_flags32(value);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    1 + modrm.len,
                    || format!("and {}, r/m32", dst.name()),
                    registers_before,
                    None,
                )?))
            }
            0x05 if !has_fs_prefix => {
                let imm = self.image.read_u32_va(eip + 1)?;
                let old = self.cpu.eax;
                let value = old.wrapping_add(imm);
                self.cpu.eax = value;
                self.set_add_flags32(old, imm, value);
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("add eax, 0x{imm:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0x85 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.read_rm32(&modrm)?;
                let rhs = self.get_reg(Reg32::from_bits(modrm.reg)?);
                self.set_logic_flags32(lhs & rhs);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "test r/m32, r32",
                    registers_before,
                    None,
                )?))
            }
            0xA8 if !has_fs_prefix => {
                let imm = self.image.read_u8_va(eip + 1)?;
                let value = self.get_reg8(0)? & imm;
                self.set_logic_flags8(value);
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    2,
                    || format!("test al, 0x{imm:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0xA9 if !has_fs_prefix => {
                let imm = self.image.read_u32_va(eip + 1)?;
                let value = self.cpu.eax & imm;
                self.set_logic_flags32(value);
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("test eax, 0x{imm:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0x84 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.read_rm8(&modrm)?;
                let rhs = self.get_reg8(modrm.reg)?;
                self.set_logic_flags8(lhs & rhs);
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "test r/m8, r8",
                    registers_before,
                    None,
                )?))
            }
            0xF6 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                match modrm.reg {
                    0 => {
                        let imm_off = eip + 1 + modrm.len as u32;
                        let imm = self.image.read_u8_va(imm_off)?;
                        let value = self.read_rm8(&modrm)? & imm;
                        self.set_logic_flags8(value);
                        self.cpu.eip = imm_off + 1;
                        Ok(StepResult::Continue(self.event_lazy(
                            step,
                            eip,
                            1 + modrm.len + 1,
                            || format!("test r/m8, 0x{imm:02X}"),
                            registers_before,
                            None,
                        )?))
                    }
                    2 => {
                        let value = !self.read_rm8(&modrm)?;
                        self.write_rm8(&modrm, value)?;
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "not r/m8".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    3 => {
                        let old = self.read_rm8(&modrm)?;
                        let value = 0u8.wrapping_sub(old);
                        self.write_rm8(&modrm, value)?;
                        self.set_sub_flags8(0, old, value);
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "neg r/m8".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    4 => {
                        let lhs = self.get_reg8(0)? as u16;
                        let rhs = self.read_rm8(&modrm)? as u16;
                        let result = lhs.saturating_mul(rhs);
                        self.set_reg16(0, result)?;
                        self.set_mul_flags(result > u8::MAX as u16);
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "mul r/m8".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    5 => {
                        let lhs = self.get_reg8(0)? as i8 as i16;
                        let rhs = self.read_rm8(&modrm)? as i8 as i16;
                        let result = lhs.wrapping_mul(rhs);
                        self.set_reg16(0, result as u16)?;
                        self.set_mul_flags(result < i8::MIN as i16 || result > i8::MAX as i16);
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "imul r/m8".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    6 => {
                        let divisor = self.read_rm8(&modrm)?;
                        if divisor == 0 {
                            return Err(PeError::Format(format!(
                                "division by zero at 0x{eip:08X}"
                            )));
                        }
                        let dividend = self.get_reg16(0)?;
                        let quotient = dividend / divisor as u16;
                        if quotient > u8::MAX as u16 {
                            return Err(PeError::Format(format!(
                                "div quotient overflow at 0x{eip:08X}"
                            )));
                        }
                        let remainder = dividend % divisor as u16;
                        self.set_reg8(0, quotient as u8)?;
                        self.set_reg8(4, remainder as u8)?;
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "div r/m8".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    7 => {
                        let divisor = self.read_rm8(&modrm)? as i8 as i16;
                        if divisor == 0 {
                            return Err(PeError::Format(format!(
                                "division by zero at 0x{eip:08X}"
                            )));
                        }
                        let dividend = self.get_reg16(0)? as i16;
                        let quotient = dividend / divisor;
                        if quotient < i8::MIN as i16 || quotient > i8::MAX as i16 {
                            return Err(PeError::Format(format!(
                                "idiv quotient overflow at 0x{eip:08X}"
                            )));
                        }
                        let remainder = dividend % divisor;
                        self.set_reg8(0, quotient as i8 as u8)?;
                        self.set_reg8(4, remainder as i8 as u8)?;
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "idiv r/m8".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    _ => Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        format!("opcode F6 /{} is not implemented", modrm.reg),
                    ))),
                }
            }
            0xFE if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                match modrm.reg {
                    0 => {
                        let old = self.read_rm8(&modrm)?;
                        let value = old.wrapping_add(1);
                        self.write_rm8(&modrm, value)?;
                        self.set_inc_flags8(old, value);
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "inc r/m8".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    1 => {
                        let old = self.read_rm8(&modrm)?;
                        let value = old.wrapping_sub(1);
                        self.write_rm8(&modrm, value)?;
                        self.set_dec_flags8(old, value);
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "dec r/m8".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    _ => Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        format!("opcode FE /{} is not implemented", modrm.reg),
                    ))),
                }
            }
            0xF7 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                match modrm.reg {
                    0 => {
                        let imm_off = eip + 1 + modrm.len as u32;
                        let imm = self.image.read_u32_va(imm_off)?;
                        let value = self.read_rm32(&modrm)? & imm;
                        self.set_logic_flags32(value);
                        self.cpu.eip = imm_off + 4;
                        Ok(StepResult::Continue(self.event_lazy(
                            step,
                            eip,
                            1 + modrm.len + 4,
                            || format!("test r/m32, 0x{imm:08X}"),
                            registers_before,
                            None,
                        )?))
                    }
                    2 => {
                        let value = !self.read_rm32(&modrm)?;
                        self.write_rm32(&modrm, value)?;
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "not r/m32".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    3 => {
                        let old = self.read_rm32(&modrm)?;
                        let value = 0u32.wrapping_sub(old);
                        self.write_rm32(&modrm, value)?;
                        self.set_sub_flags32(0, old, value);
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "neg r/m32".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    4 => {
                        let lhs = self.cpu.eax as u64;
                        let rhs = self.read_rm32(&modrm)? as u64;
                        let result = lhs.wrapping_mul(rhs);
                        self.cpu.eax = result as u32;
                        self.cpu.edx = (result >> 32) as u32;
                        self.set_mul_flags(self.cpu.edx != 0);
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "mul r/m32".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    5 => {
                        let lhs = self.cpu.eax as i32 as i64;
                        let rhs = self.read_rm32(&modrm)? as i32 as i64;
                        let result = lhs.wrapping_mul(rhs);
                        self.cpu.eax = result as i32 as u32;
                        self.cpu.edx = (result >> 32) as u32;
                        self.set_mul_flags(result < i32::MIN as i64 || result > i32::MAX as i64);
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "imul r/m32".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    6 => {
                        let divisor = self.read_rm32(&modrm)?;
                        if divisor == 0 {
                            return Err(PeError::Format(format!(
                                "division by zero at 0x{eip:08X}"
                            )));
                        }
                        let dividend = ((self.cpu.edx as u64) << 32) | self.cpu.eax as u64;
                        let quotient = dividend / divisor as u64;
                        if quotient > u32::MAX as u64 {
                            return Err(PeError::Format(format!(
                                "div quotient overflow at 0x{eip:08X}"
                            )));
                        }
                        let remainder = dividend % divisor as u64;
                        self.cpu.eax = quotient as u32;
                        self.cpu.edx = remainder as u32;
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "div r/m32".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    7 => {
                        let divisor = self.read_rm32(&modrm)? as i32 as i64;
                        if divisor == 0 {
                            return Err(PeError::Format(format!(
                                "division by zero at 0x{eip:08X}"
                            )));
                        }
                        let dividend = (((self.cpu.edx as u64) << 32) | self.cpu.eax as u64) as i64;
                        let quotient = dividend / divisor;
                        if quotient < i32::MIN as i64 || quotient > i32::MAX as i64 {
                            return Err(PeError::Format(format!(
                                "idiv quotient overflow at 0x{eip:08X}"
                            )));
                        }
                        let remainder = dividend % divisor;
                        self.cpu.eax = quotient as i32 as u32;
                        self.cpu.edx = remainder as i32 as u32;
                        self.cpu.eip = eip + 1 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event(
                            step,
                            eip,
                            1 + modrm.len,
                            "idiv r/m32".to_string(),
                            registers_before,
                            None,
                        )?))
                    }
                    _ => Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        format!("opcode F7 /{} is not implemented", modrm.reg),
                    ))),
                }
            }
            0x3B if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.get_reg(Reg32::from_bits(modrm.reg)?);
                let rhs = self.read_rm32(&modrm)?;
                self.set_sub_flags32(lhs, rhs, lhs.wrapping_sub(rhs));
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "cmp r32, r/m32",
                    registers_before,
                    None,
                )?))
            }
            0x39 if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                let lhs = self.read_rm32(&modrm)?;
                let rhs = self.get_reg(Reg32::from_bits(modrm.reg)?);
                self.set_sub_flags32(lhs, rhs, lhs.wrapping_sub(rhs));
                self.cpu.eip = eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1 + modrm.len,
                    "cmp r/m32, r32",
                    registers_before,
                    None,
                )?))
            }
            0x3C if !has_fs_prefix => {
                let imm = self.image.read_u8_va(eip + 1)?;
                let lhs = self.get_reg8(0)?;
                self.set_sub_flags8(lhs, imm, lhs.wrapping_sub(imm));
                self.cpu.eip = eip + 2;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    2,
                    || format!("cmp al, 0x{imm:02X}"),
                    registers_before,
                    None,
                )?))
            }
            0x3D if !has_fs_prefix => {
                let imm = self.image.read_u32_va(eip + 1)?;
                let lhs = self.cpu.eax;
                self.set_sub_flags32(lhs, imm, lhs.wrapping_sub(imm));
                self.cpu.eip = eip + 5;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("cmp eax, 0x{imm:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0xC0 if !has_fs_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let imm_off = op_eip + 1 + modrm.len as u32;
                let count = self.image.read_u8_va(imm_off)? & 0x1f;
                let old = self.read_rm8(&modrm)?;
                let value = match modrm.reg {
                    4 => old.wrapping_shl(count as u32),
                    5 => old.wrapping_shr(count as u32),
                    7 => ((old as i8) >> count) as u8,
                    _ => {
                        return Ok(StepResult::Unsupported(self.unsupported(
                            step,
                            eip,
                            format!("opcode C0 /{} is not implemented", modrm.reg),
                        )));
                    }
                };
                self.write_rm8(&modrm, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = imm_off + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len as usize + 1 + modrm.len + 1,
                    format!("shift r/m8 /{}, {}", modrm.reg, count),
                    registers_before,
                    None,
                )?))
            }
            0xC1 if !has_fs_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let imm_off = op_eip + 1 + modrm.len as u32;
                let count = self.image.read_u8_va(imm_off)? & 0x1f;
                let kind = if has_operand16_prefix {
                    let old = self.read_rm16(&modrm)?;
                    let value = match modrm.reg {
                        4 => old.wrapping_shl(count as u32),
                        5 => old.wrapping_shr(count as u32),
                        7 => ((old as i16) >> count) as u16,
                        _ => {
                            return Ok(StepResult::Unsupported(self.unsupported(
                                step,
                                eip,
                                format!("opcode C1 /{} is not implemented", modrm.reg),
                            )));
                        }
                    };
                    self.write_rm16(&modrm, value)?;
                    self.set_logic_flags16(value);
                    "r/m16"
                } else {
                    let old = self.read_rm32(&modrm)?;
                    let value = match modrm.reg {
                        4 => old.wrapping_shl(count as u32),
                        5 => old.wrapping_shr(count as u32),
                        7 => ((old as i32) >> count) as u32,
                        _ => {
                            return Ok(StepResult::Unsupported(self.unsupported(
                                step,
                                eip,
                                format!("opcode C1 /{} is not implemented", modrm.reg),
                            )));
                        }
                    };
                    self.write_rm32(&modrm, value)?;
                    self.set_logic_flags32(value);
                    "r/m32"
                };
                self.cpu.eip = imm_off + 1;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len as usize + 1 + modrm.len + 1,
                    format!("shift {kind} /{}, {}", modrm.reg, count),
                    registers_before,
                    None,
                )?))
            }
            0xD0 if !has_fs_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let old = self.read_rm8(&modrm)?;
                let value = match modrm.reg {
                    4 => old.wrapping_shl(1),
                    5 => old.wrapping_shr(1),
                    7 => ((old as i8) >> 1) as u8,
                    _ => {
                        return Ok(StepResult::Unsupported(self.unsupported(
                            step,
                            eip,
                            format!("opcode D0 /{} is not implemented", modrm.reg),
                        )));
                    }
                };
                self.write_rm8(&modrm, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = op_eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len as usize + 1 + modrm.len,
                    format!("shift r/m8 /{}, 1", modrm.reg),
                    registers_before,
                    None,
                )?))
            }
            0xD1 if !has_fs_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let kind = if has_operand16_prefix {
                    let old = self.read_rm16(&modrm)?;
                    let value = match modrm.reg {
                        4 => old.wrapping_shl(1),
                        5 => old.wrapping_shr(1),
                        7 => ((old as i16) >> 1) as u16,
                        _ => {
                            return Ok(StepResult::Unsupported(self.unsupported(
                                step,
                                eip,
                                format!("opcode D1 /{} is not implemented", modrm.reg),
                            )));
                        }
                    };
                    self.write_rm16(&modrm, value)?;
                    self.set_logic_flags16(value);
                    "r/m16"
                } else {
                    let old = self.read_rm32(&modrm)?;
                    let value = match modrm.reg {
                        4 => old.wrapping_shl(1),
                        5 => old.wrapping_shr(1),
                        7 => ((old as i32) >> 1) as u32,
                        _ => {
                            return Ok(StepResult::Unsupported(self.unsupported(
                                step,
                                eip,
                                format!("opcode D1 /{} is not implemented", modrm.reg),
                            )));
                        }
                    };
                    self.write_rm32(&modrm, value)?;
                    self.set_logic_flags32(value);
                    "r/m32"
                };
                self.cpu.eip = op_eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len as usize + 1 + modrm.len,
                    format!("shift {kind} /{}, 1", modrm.reg),
                    registers_before,
                    None,
                )?))
            }
            0xD2 if !has_fs_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let count = self.get_reg8(1)? & 0x1f;
                let old = self.read_rm8(&modrm)?;
                let value = match modrm.reg {
                    4 => old.wrapping_shl(count as u32),
                    5 => old.wrapping_shr(count as u32),
                    7 => ((old as i8) >> count) as u8,
                    _ => {
                        return Ok(StepResult::Unsupported(self.unsupported(
                            step,
                            eip,
                            format!("opcode D2 /{} is not implemented", modrm.reg),
                        )));
                    }
                };
                self.write_rm8(&modrm, value)?;
                self.set_logic_flags8(value);
                self.cpu.eip = op_eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len as usize + 1 + modrm.len,
                    format!("shift r/m8 /{}, cl({count})", modrm.reg),
                    registers_before,
                    None,
                )?))
            }
            0xD3 if !has_fs_prefix => {
                let modrm = self.decode_modrm(op_eip + 1)?;
                let count = self.get_reg8(1)? & 0x1f;
                let kind = if has_operand16_prefix {
                    let old = self.read_rm16(&modrm)?;
                    let value = match modrm.reg {
                        4 => old.wrapping_shl(count as u32),
                        5 => old.wrapping_shr(count as u32),
                        7 => ((old as i16) >> count) as u16,
                        _ => {
                            return Ok(StepResult::Unsupported(self.unsupported(
                                step,
                                eip,
                                format!("opcode D3 /{} is not implemented", modrm.reg),
                            )));
                        }
                    };
                    self.write_rm16(&modrm, value)?;
                    self.set_logic_flags16(value);
                    "r/m16"
                } else {
                    let old = self.read_rm32(&modrm)?;
                    let value = match modrm.reg {
                        4 => old.wrapping_shl(count as u32),
                        5 => old.wrapping_shr(count as u32),
                        7 => ((old as i32) >> count) as u32,
                        _ => {
                            return Ok(StepResult::Unsupported(self.unsupported(
                                step,
                                eip,
                                format!("opcode D3 /{} is not implemented", modrm.reg),
                            )));
                        }
                    };
                    self.write_rm32(&modrm, value)?;
                    self.set_logic_flags32(value);
                    "r/m32"
                };
                self.cpu.eip = op_eip + 1 + modrm.len as u32;
                Ok(StepResult::Continue(self.event(
                    step,
                    eip,
                    prefix_len as usize + 1 + modrm.len,
                    format!("shift {kind} /{}, cl({count})", modrm.reg),
                    registers_before,
                    None,
                )?))
            }
            0xE8 if !has_fs_prefix => {
                let rel = self.image.read_u32_va(eip + 1)? as i32;
                let return_va = eip + 5;
                let target = ((return_va as i32).wrapping_add(rel)) as u32;
                if self.should_skip_direct_call(target) {
                    self.cpu.eax = self.skipped_call_return_value(target);
                    self.cpu.eip = return_va;
                    return Ok(StepResult::Continue(self.event_lazy(
                        step,
                        eip,
                        5,
                        || format!("call 0x{target:08X} ; skipped crt helper"),
                        registers_before,
                        None,
                    )?));
                }
                let stack = self.push_u32(return_va, "call-return")?;
                self.cpu.eip = target;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("call 0x{target:08X}"),
                    registers_before,
                    stack,
                )?))
            }
            0xE9 if !has_fs_prefix => {
                let rel = self.image.read_u32_va(eip + 1)? as i32;
                let target = ((eip + 5) as i32).wrapping_add(rel) as u32;
                self.cpu.eip = target;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    5,
                    || format!("jmp 0x{target:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0xEB if !has_fs_prefix => {
                let rel = self.image.read_u8_va(eip + 1)? as i8 as i32;
                let target = ((eip + 2) as i32).wrapping_add(rel) as u32;
                self.cpu.eip = target;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    2,
                    || format!("jmp short 0x{target:08X}"),
                    registers_before,
                    None,
                )?))
            }
            0xE3 if !has_fs_prefix => {
                let rel = self.image.read_u8_va(eip + 1)? as i8 as i32;
                let target = ((eip + 2) as i32).wrapping_add(rel) as u32;
                let taken = self.cpu.ecx == 0;
                self.cpu.eip = if taken { target } else { eip + 2 };
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    2,
                    || format!("jecxz 0x{target:08X} taken={taken}"),
                    registers_before,
                    None,
                )?))
            }
            0x70..=0x7F if !has_fs_prefix => {
                let rel = self.image.read_u8_va(eip + 1)? as i8 as i32;
                let target = ((eip + 2) as i32).wrapping_add(rel) as u32;
                let code = opcode & 0x0f;
                let taken = self.condition(code)?;
                self.cpu.eip = if taken { target } else { eip + 2 };
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    2,
                    || format!("jcc short 0x{target:08X} taken={taken}"),
                    registers_before,
                    None,
                )?))
            }
            0x0F if !has_fs_prefix => {
                let op2 = self.image.read_u8_va(op_eip + 1)?;
                let prefix_len = op_eip - eip;
                match op2 {
                    0x80..=0x8F => {
                        let rel = self.image.read_u32_va(op_eip + 2)? as i32;
                        let next = op_eip + 6;
                        let target = (next as i32).wrapping_add(rel) as u32;
                        let code = op2 & 0x0f;
                        let taken = self.condition(code)?;
                        self.cpu.eip = if taken { target } else { next };
                        Ok(StepResult::Continue(self.event_lazy(
                            step,
                            eip,
                            (prefix_len + 6) as usize,
                            || format!("jcc near 0x{target:08X} taken={taken}"),
                            registers_before,
                            None,
                        )?))
                    }
                    0x90..=0x9F => {
                        let modrm = self.decode_modrm(op_eip + 2)?;
                        let code = op2 & 0x0f;
                        let value = u8::from(self.condition(code)?);
                        self.write_rm8(&modrm, value)?;
                        self.cpu.eip = op_eip + 2 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event_lazy(
                            step,
                            eip,
                            prefix_len as usize + 2 + modrm.len,
                            || format!("setcc r/m8 value={value}"),
                            registers_before,
                            None,
                        )?))
                    }
                    0xAF => {
                        let modrm = self.decode_modrm(op_eip + 2)?;
                        let dst = Reg32::from_bits(modrm.reg)?;
                        let value = (self.get_reg(dst) as i32)
                            .wrapping_mul(self.read_rm32(&modrm)? as i32)
                            as u32;
                        self.set_reg(dst, value);
                        self.set_logic_flags32(value);
                        self.cpu.eip = op_eip + 2 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event_lazy(
                            step,
                            eip,
                            prefix_len as usize + 2 + modrm.len,
                            || format!("imul {}, r/m32", dst.name()),
                            registers_before,
                            None,
                        )?))
                    }
                    0xB6 => {
                        let modrm = self.decode_modrm(op_eip + 2)?;
                        let value = self.read_rm8(&modrm)?;
                        self.cpu.eip = op_eip + 2 + modrm.len as u32;
                        if has_operand16_prefix {
                            self.set_reg16(modrm.reg, value as u16)?;
                            Ok(StepResult::Continue(self.event_static(
                                step,
                                eip,
                                prefix_len as usize + 2 + modrm.len,
                                "movzx r16, r/m8",
                                registers_before,
                                None,
                            )?))
                        } else {
                            let dst = Reg32::from_bits(modrm.reg)?;
                            self.set_reg(dst, value as u32);
                            Ok(StepResult::Continue(self.event_lazy(
                                step,
                                eip,
                                2 + modrm.len,
                                || format!("movzx {}, r/m8", dst.name()),
                                registers_before,
                                None,
                            )?))
                        }
                    }
                    0xB7 => {
                        let modrm = self.decode_modrm(op_eip + 2)?;
                        let value = self.read_rm16(&modrm)?;
                        self.cpu.eip = op_eip + 2 + modrm.len as u32;
                        if has_operand16_prefix {
                            self.set_reg16(modrm.reg, value)?;
                            Ok(StepResult::Continue(self.event_static(
                                step,
                                eip,
                                prefix_len as usize + 2 + modrm.len,
                                "movzx r16, r/m16",
                                registers_before,
                                None,
                            )?))
                        } else {
                            let dst = Reg32::from_bits(modrm.reg)?;
                            self.set_reg(dst, value as u32);
                            Ok(StepResult::Continue(self.event_lazy(
                                step,
                                eip,
                                prefix_len as usize + 2 + modrm.len,
                                || format!("movzx {}, r/m16", dst.name()),
                                registers_before,
                                None,
                            )?))
                        }
                    }
                    0xBE => {
                        let modrm = self.decode_modrm(op_eip + 2)?;
                        let value = self.read_rm8(&modrm)?;
                        self.cpu.eip = op_eip + 2 + modrm.len as u32;
                        if has_operand16_prefix {
                            self.set_reg16(modrm.reg, value as i8 as i16 as u16)?;
                            Ok(StepResult::Continue(self.event_static(
                                step,
                                eip,
                                prefix_len as usize + 2 + modrm.len,
                                "movsx r16, r/m8",
                                registers_before,
                                None,
                            )?))
                        } else {
                            let dst = Reg32::from_bits(modrm.reg)?;
                            self.set_reg(dst, value as i8 as i32 as u32);
                            Ok(StepResult::Continue(self.event_lazy(
                                step,
                                eip,
                                prefix_len as usize + 2 + modrm.len,
                                || format!("movsx {}, r/m8", dst.name()),
                                registers_before,
                                None,
                            )?))
                        }
                    }
                    0xBF => {
                        let modrm = self.decode_modrm(op_eip + 2)?;
                        let dst = Reg32::from_bits(modrm.reg)?;
                        let value = self.read_rm32(&modrm)? as i16 as i32 as u32;
                        self.set_reg(dst, value);
                        self.cpu.eip = op_eip + 2 + modrm.len as u32;
                        Ok(StepResult::Continue(self.event_lazy(
                            step,
                            eip,
                            prefix_len as usize + 2 + modrm.len,
                            || format!("movsx {}, r/m16", dst.name()),
                            registers_before,
                            None,
                        )?))
                    }
                    _ => Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        format!("unsupported 0F opcode 0x{op2:02X}"),
                    ))),
                }
            }
            0xC9 if !has_fs_prefix => {
                self.cpu.esp = self.cpu.ebp;
                self.cpu.ebp = self.image.read_u32_va(self.cpu.esp)?;
                self.cpu.esp = self.cpu.esp.wrapping_add(4);
                self.cpu.eip = eip + 1;
                Ok(StepResult::Continue(self.event_static(
                    step,
                    eip,
                    1,
                    "leave",
                    registers_before,
                    None,
                )?))
            }
            0xC3 | 0xC2 if !has_fs_prefix => {
                let ret = self.image.read_u32_va(self.cpu.esp)?;
                let extra = if opcode == 0xC2 {
                    self.image.read_u16_va(eip + 1)? as u32
                } else {
                    0
                };
                let esp_before = self.cpu.esp;
                self.cpu.esp = self.cpu.esp.wrapping_add(4 + extra);
                self.cpu.eip = ret;
                let stack = if self.options.record_events {
                    Some(StackEffect {
                        action: "ret".to_string(),
                        value: ret,
                        esp_before,
                        esp_after: self.cpu.esp,
                    })
                } else {
                    None
                };
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    if opcode == 0xC2 { 3 } else { 1 },
                    || format!("ret {extra}"),
                    registers_before,
                    stack,
                )?))
            }
            0xFF if !has_fs_prefix => {
                let modrm = self.decode_modrm(eip + 1)?;
                if modrm.reg == 0 {
                    let old = self.read_rm32(&modrm)?;
                    let value = old.wrapping_add(1);
                    self.write_rm32(&modrm, value)?;
                    self.set_inc_flags32(old, value);
                    self.cpu.eip = eip + 1 + modrm.len as u32;
                    return Ok(StepResult::Continue(self.event_static(
                        step,
                        eip,
                        1 + modrm.len,
                        "inc r/m32",
                        registers_before,
                        None,
                    )?));
                }
                if modrm.reg == 1 {
                    let old = self.read_rm32(&modrm)?;
                    let value = old.wrapping_sub(1);
                    self.write_rm32(&modrm, value)?;
                    self.set_dec_flags32(old, value);
                    self.cpu.eip = eip + 1 + modrm.len as u32;
                    return Ok(StepResult::Continue(self.event_static(
                        step,
                        eip,
                        1 + modrm.len,
                        "dec r/m32",
                        registers_before,
                        None,
                    )?));
                }
                if modrm.reg == 4 {
                    let addr = self.effective_address(&modrm)?;
                    let target = self.image.read_u32_va(addr)?;
                    let len = 1 + modrm.len;
                    if let Some(thunk) = self
                        .image
                        .import_by_iat_va(addr)
                        .or_else(|| self.image.import_by_stub_va(target))
                        .cloned()
                    {
                        let return_va = self.image.read_u32_va(self.cpu.esp)?;
                        let event = self.event_lazy(
                            step,
                            eip,
                            len,
                            || {
                                format!(
                                    "jmp dword ptr [0x{addr:08X}] => {}!{}",
                                    thunk.dll, thunk.name
                                )
                            },
                            registers_before,
                            None,
                        )?;
                        let should_break = self
                            .options
                            .break_on_api
                            .as_deref()
                            .is_some_and(|api| api.eq_ignore_ascii_case(&thunk.name));
                        if !self.options.continue_after_imports || should_break {
                            return Ok(StepResult::ImportHit(
                                event,
                                ImportCall {
                                    eip,
                                    return_va,
                                    thunk,
                                },
                            ));
                        }
                        return match self.execute_api_shim(step, eip, return_va, &thunk)? {
                            ApiShimResult::Handled => Ok(StepResult::Continue(event)),
                            ApiShimResult::MessageWait {
                                step,
                                eip,
                                tick_count,
                            } => Ok(StepResult::MessageWait {
                                step,
                                eip,
                                tick_count,
                            }),
                            ApiShimResult::Unsupported => {
                                Ok(StepResult::UnsupportedApi(UnsupportedApi {
                                    step,
                                    eip,
                                    dll: thunk.dll,
                                    name: thunk.name,
                                    registers: self.cpu,
                                }))
                            }
                        };
                    }
                    self.cpu.eip = target;
                    return Ok(StepResult::Continue(self.event_lazy(
                        step,
                        eip,
                        len,
                        || format!("jmp dword ptr [0x{addr:08X}]"),
                        registers_before,
                        None,
                    )?));
                }
                if modrm.reg != 2 {
                    return Ok(StepResult::Unsupported(self.unsupported(
                        step,
                        eip,
                        "only inc r/m32, call r/m32, and jmp r/m32 are implemented for opcode FF"
                            .to_string(),
                    )));
                }
                let addr = self.effective_address(&modrm)?;
                let target = self.image.read_u32_va(addr)?;
                let len = 1 + modrm.len;
                let return_va = eip + len as u32;
                let stack = self.push_u32(return_va, "call-return")?;
                if let Some(thunk) = self
                    .image
                    .import_by_iat_va(addr)
                    .or_else(|| self.image.import_by_stub_va(target))
                    .cloned()
                {
                    self.cpu.eip = target;
                    let event = self.event_lazy(
                        step,
                        eip,
                        len,
                        || {
                            format!(
                                "call dword ptr [0x{addr:08X}] => {}!{}",
                                thunk.dll, thunk.name
                            )
                        },
                        registers_before,
                        stack,
                    )?;
                    let should_break = self
                        .options
                        .break_on_api
                        .as_deref()
                        .is_some_and(|api| api.eq_ignore_ascii_case(&thunk.name));
                    if !self.options.continue_after_imports || should_break {
                        return Ok(StepResult::ImportHit(
                            event,
                            ImportCall {
                                eip,
                                return_va,
                                thunk,
                            },
                        ));
                    }
                    return match self.execute_api_shim(step, eip, return_va, &thunk)? {
                        ApiShimResult::Handled => Ok(StepResult::Continue(event)),
                        ApiShimResult::MessageWait {
                            step,
                            eip,
                            tick_count,
                        } => Ok(StepResult::MessageWait {
                            step,
                            eip,
                            tick_count,
                        }),
                        ApiShimResult::Unsupported => {
                            Ok(StepResult::UnsupportedApi(UnsupportedApi {
                                step,
                                eip,
                                dll: thunk.dll,
                                name: thunk.name,
                                registers: self.cpu,
                            }))
                        }
                    };
                }
                self.cpu.eip = target;
                Ok(StepResult::Continue(self.event_lazy(
                    step,
                    eip,
                    len,
                    || format!("call dword ptr [0x{addr:08X}]"),
                    registers_before,
                    stack,
                )?))
            }
            _ => Ok(StepResult::Unsupported(self.unsupported(
                step,
                eip,
                format!(
                    "unsupported opcode{} 0x{opcode:02X}",
                    if has_fs_prefix {
                        " after fs prefix"
                    } else {
                        ""
                    }
                ),
            ))),
        }
    }

    fn event(
        &self,
        step: usize,
        eip: u32,
        len: usize,
        instruction: String,
        registers_before: CpuState,
        stack: Option<StackEffect>,
    ) -> Result<TraceEvent> {
        if !self.options.record_events {
            return Ok(self.empty_event(step, eip, registers_before));
        }
        Ok(TraceEvent {
            step,
            eip,
            bytes: self.bytes_at(eip, len),
            instruction,
            registers_before,
            stack,
        })
    }

    fn event_static(
        &self,
        step: usize,
        eip: u32,
        len: usize,
        instruction: &'static str,
        registers_before: CpuState,
        stack: Option<StackEffect>,
    ) -> Result<TraceEvent> {
        if !self.options.record_events {
            return Ok(self.empty_event(step, eip, registers_before));
        }
        self.event(
            step,
            eip,
            len,
            instruction.to_string(),
            registers_before,
            stack,
        )
    }

    fn event_lazy<F>(
        &self,
        step: usize,
        eip: u32,
        len: usize,
        instruction: F,
        registers_before: CpuState,
        stack: Option<StackEffect>,
    ) -> Result<TraceEvent>
    where
        F: FnOnce() -> String,
    {
        if !self.options.record_events {
            return Ok(self.empty_event(step, eip, registers_before));
        }
        self.event(step, eip, len, instruction(), registers_before, stack)
    }

    fn empty_event(&self, step: usize, eip: u32, registers_before: CpuState) -> TraceEvent {
        TraceEvent {
            step,
            eip,
            bytes: String::new(),
            instruction: String::new(),
            registers_before,
            stack: None,
        }
    }

    fn unsupported(&self, step: usize, eip: u32, reason: String) -> UnsupportedOpcode {
        UnsupportedOpcode {
            step,
            eip,
            bytes: self.bytes_at(eip, 8),
            reason,
            registers: self.cpu,
        }
    }

    fn bytes_at(&self, eip: u32, max_len: usize) -> String {
        let mut bytes = Vec::new();
        for i in 0..max_len {
            match self.image.read_u8_va(eip + i as u32) {
                Ok(byte) => bytes.push(byte),
                Err(_) => break,
            }
        }
        bytes
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn push_u32(&mut self, value: u32, action: &str) -> Result<Option<StackEffect>> {
        let esp_before = self.cpu.esp;
        self.cpu.esp = self.cpu.esp.wrapping_sub(4);
        self.image.write_u32_va(self.cpu.esp, value)?;
        if self.options.record_events {
            Ok(Some(StackEffect {
                action: action.to_string(),
                value,
                esp_before,
                esp_after: self.cpu.esp,
            }))
        } else {
            Ok(None)
        }
    }

    fn execute_api_shim(
        &mut self,
        step: usize,
        eip: u32,
        return_va: u32,
        thunk: &ImportThunk,
    ) -> Result<ApiShimResult> {
        let Some(arg_count) = api_arg_count(&thunk.dll, &thunk.name) else {
            return Ok(ApiShimResult::Unsupported);
        };
        let args = (0..arg_count)
            .map(|index| self.stack_arg(index))
            .collect::<Result<Vec<_>>>()?;
        let mut detail = String::from("handled");
        let mut deferred_call = None;
        let result = match thunk.name.as_str() {
            "GetVersion" => 0xC000_0A04,
            "GetTickCount" => {
                detail = "returned virtual OS tick count".to_string();
                self.runtime.tick_count
            }
            "GetCommandLineA" => self.ensure_command_line()?,
            "GetModuleHandleA" => self.image.image_base,
            "GetModuleFileNameA" => {
                let buffer = args[1];
                let size = args[2] as usize;
                self.write_c_string_limited(buffer, size, "C:\\RUNTIME\\program.exe")?
            }
            "GetStartupInfoA" => {
                let ptr = args[0];
                self.write_zeroes(ptr, 68)?;
                self.image.write_u32_va(ptr, 68)?;
                0
            }
            "GetVersionExA" => {
                let ptr = args[0];
                let size = self.image.read_u32_va(ptr).unwrap_or(148).max(20);
                self.write_zeroes(ptr, size.min(148) as usize)?;
                self.image.write_u32_va(ptr, size)?;
                self.image.write_u32_va(ptr + 4, 4)?;
                self.image.write_u32_va(ptr + 8, 10)?;
                self.image.write_u32_va(ptr + 12, 2222)?;
                self.image.write_u32_va(ptr + 16, 1)?;
                detail = "reported Windows 98 compatible version".to_string();
                1
            }
            "GetStockObject" => self.next_handle(),
            "FindWindowA" => {
                detail = "no existing window".to_string();
                0
            }
            "timeGetDevCaps" => {
                let caps = args[0];
                self.image.write_u32_va(caps, 1)?;
                self.image.write_u32_va(caps + 4, 1000)?;
                0
            }
            "timeBeginPeriod" | "timeEndPeriod" => 0,
            "timeKillEvent" => {
                if self.runtime.timer_handle == args[0] {
                    self.runtime.timer_message_enabled = false;
                    detail = format!("disabled virtual multimedia timer id 0x{:08X}", args[0]);
                }
                0
            }
            "timeSetEvent" => {
                let handle = self.next_handle();
                if args[2] == 0x0040_2117 {
                    self.runtime.timer_message_enabled = true;
                    self.runtime.timer_handle = handle;
                    self.runtime.timer_message_hwnd = 0;
                    self.runtime.timer_message_id = WM_USER;
                    self.runtime.timer_message_wparam = 0;
                    self.runtime.timer_message_lparam = 0;
                    self.runtime.timer_period_ms = args[0].max(1);
                    self.runtime.last_timer_message_tick = self.runtime.tick_count;
                    detail = format!(
                        "timer id 0x{handle:08X}; enabled WM_USER pulse period={}ms",
                        self.runtime.timer_period_ms
                    );
                } else {
                    detail = format!("timer id 0x{handle:08X}");
                }
                handle
            }
            "SetTimer" => {
                let hwnd = args[0];
                let requested_id = args[1];
                let id = if requested_id != 0 {
                    requested_id
                } else {
                    self.next_handle()
                };
                self.runtime.timer_message_enabled = true;
                self.runtime.timer_handle = id;
                self.runtime.timer_message_hwnd = hwnd;
                self.runtime.timer_message_id = WM_TIMER;
                self.runtime.timer_message_wparam = id;
                self.runtime.timer_message_lparam = args[3];
                self.runtime.timer_period_ms = args[2].max(1);
                self.runtime.last_timer_message_tick = self.runtime.tick_count;
                if args[3] != 0 {
                    detail = format!(
                        "enabled virtual WM_TIMER id 0x{id:08X} period={}ms; callback 0x{:08X}",
                        self.runtime.timer_period_ms, args[3]
                    );
                } else {
                    detail = format!(
                        "enabled virtual WM_TIMER id 0x{id:08X} period={}ms",
                        self.runtime.timer_period_ms
                    );
                }
                id
            }
            "KillTimer" => {
                let id = args[1];
                if self.runtime.timer_handle == id || self.runtime.timer_message_wparam == id {
                    self.runtime.timer_message_enabled = false;
                    detail = format!("disabled virtual WM_TIMER id 0x{id:08X}");
                }
                1
            }
            "joyGetNumDevs" => {
                detail = "no joystick devices".to_string();
                0
            }
            "joyGetPosEx" | "joyGetDevCapsA" => {
                detail = "joystick unavailable".to_string();
                167
            }
            "midiStreamOpen" => {
                let handle = self.next_handle();
                if args[0] != 0 {
                    self.image.write_u32_va(args[0], handle)?;
                }
                self.runtime.midi_streams.insert(
                    handle,
                    VirtualMidiStream {
                        callback: args[3],
                        instance: args[4],
                        flags: args[5],
                        tempo: 500_000,
                        division: self.midi_time_division(),
                        pending: Vec::new(),
                        queued_until_ms: 0,
                        last_out_frame: 0,
                        last_done_frame: 0,
                    },
                );
                detail = format!(
                    "virtual midi stream handle 0x{handle:08X} callback=0x{:08X} instance=0x{:08X} flags=0x{:08X}",
                    args[3], args[4], args[5]
                );
                0
            }
            "midiOutGetVolume" => {
                if args[1] != 0 {
                    self.image.write_u32_va(args[1], 0x8000_8000)?;
                }
                0
            }
            "midiOutPrepareHeader" => {
                self.prepare_midi_header(args[1])?;
                detail = format!("prepared MIDIHDR 0x{:08X}", args[1]);
                0
            }
            "midiStreamOut" => {
                let timing = self.queue_midi_stream_header(args[0], args[1])?;
                detail = format!(
                    "queued virtual MIDIHDR 0x{:08X} on stream 0x{:08X}; due in {}ms bytes={} events={} ticks={}",
                    args[1],
                    args[0],
                    timing.duration_ms,
                    timing.byte_len,
                    timing.event_count,
                    timing.tick_span
                );
                0
            }
            "midiOutUnprepareHeader" => {
                self.unprepare_midi_header(args[1])?;
                detail = format!("unprepared MIDIHDR 0x{:08X}", args[1]);
                0
            }
            "midiOutShortMsg" => {
                let message = args[1];
                let status = (message & 0xff) as u8;
                let data1 = ((message >> 8) & 0xff) as u8;
                let data2 = ((message >> 16) & 0xff) as u8;
                self.emit_midi_short_event(0, None, status, data1, data2, "short_msg");
                detail = format!(
                    "queued MIDI short message status=0x{status:02X} data=0x{data1:02X},0x{data2:02X}"
                );
                0
            }
            "midiOutSetVolume" => {
                let volume = args[1];
                let left = (volume & 0xffff) as u16;
                let right = ((volume >> 16) & 0xffff) as u16;
                self.runtime.audio_events.push(AudioEvent::Volume {
                    frame_counter: self.runtime.frame_counter,
                    left,
                    right,
                });
                detail = format!("queued MIDI volume left={left} right={right}");
                0
            }
            "midiOutReset" => {
                self.reset_midi_stream_headers(args[0])?;
                self.emit_midi_reset_event("midiOutReset");
                0
            }
            "midiStreamPause" => {
                self.emit_midi_control_event("pause");
                0
            }
            "midiStreamRestart" => {
                self.emit_midi_control_event("restart");
                0
            }
            "midiStreamClose" => {
                self.runtime.midi_streams.remove(&args[0]);
                self.emit_midi_reset_event("midiStreamClose");
                0
            }
            "midiStreamProperty" => 0,
            "HeapCreate" => {
                let handle = self.next_handle();
                detail = format!("heap handle 0x{handle:08X}");
                handle
            }
            "GetProcessHeap" => self.runtime.process_heap,
            "HeapAlloc" => {
                let size = args[2].max(1);
                let ptr = self.alloc_heap(size as usize, 8)?;
                detail = format!("allocated {size} bytes at 0x{ptr:08X}");
                ptr
            }
            "HeapFree" => {
                let ptr = args[2];
                let freed = self.free_heap(ptr);
                detail = if freed {
                    format!("freed 0x{ptr:08X}")
                } else {
                    format!("ignored unknown heap pointer 0x{ptr:08X}")
                };
                1
            }
            "GlobalAlloc" | "LocalAlloc" => {
                let size = args[1].max(1);
                let ptr = self.alloc_heap(size as usize, 8)?;
                detail = format!("allocated {size} bytes at 0x{ptr:08X}");
                ptr
            }
            "GlobalLock" | "GlobalHandle" => args[0],
            "GlobalUnlock" => 1,
            "GlobalFree" | "LocalFree" => {
                let ptr = args[0];
                let freed = self.free_heap(ptr);
                detail = if freed {
                    format!("freed 0x{ptr:08X}")
                } else {
                    format!("ignored unknown heap pointer 0x{ptr:08X}")
                };
                0
            }
            "LoadLibraryA" => {
                let name = self.read_optional_string(args[0])?;
                let handle = self.next_handle();
                detail = format!("module {name} => 0x{handle:08X}");
                handle
            }
            "GetProcAddress" => {
                let name = self.read_proc_name(args[1])?;
                let ptr = self.next_handle();
                detail = format!("proc {name} => 0x{ptr:08X}");
                ptr
            }
            "GetACP" | "GetOEMCP" => 949,
            "GetCPInfo" => {
                let ptr = args[1];
                self.image.write_u32_va(ptr, 2)?;
                self.image.write_u32_va(ptr + 4, 1)?;
                1
            }
            "MultiByteToWideChar" => self.shim_multibyte_to_widechar(&args, &mut detail)?,
            "WideCharToMultiByte" => self.shim_widechar_to_multibyte(&args, &mut detail)?,
            "LCMapStringA" | "LCMapStringW" => 0,
            "GetStringTypeA" | "GetStringTypeW" => 1,
            "SetHandleCount" | "SetStdHandle" | "FlushFileBuffers" => 1,
            "GetStdHandle" => self.next_handle(),
            "GetFileType" => 1,
            "GetLastError" => 0,
            "GetEnvironmentStrings" | "GetEnvironmentStringsW" => self.ensure_command_line()?,
            "FreeEnvironmentStringsA" | "FreeEnvironmentStringsW" => 1,
            "lstrlenA" => self.read_c_bytes(args[0], 4096)?.len() as u32,
            "lstrcpyA" => {
                let bytes = self.read_c_bytes(args[1], 4096)?;
                self.image.write_bytes_va(args[0], &bytes)?;
                self.image.write_u8_va(args[0] + bytes.len() as u32, 0)?;
                args[0]
            }
            "lstrcatA" => {
                let dst_len = self.read_c_bytes(args[0], 4096)?.len();
                let src = self.read_c_bytes(args[1], 4096)?;
                self.image.write_bytes_va(args[0] + dst_len as u32, &src)?;
                self.image
                    .write_u8_va(args[0] + dst_len as u32 + src.len() as u32, 0)?;
                args[0]
            }
            "lstrcmpA" => {
                let left = self.read_c_bytes(args[0], 4096)?;
                let right = self.read_c_bytes(args[1], 4096)?;
                match left.cmp(&right) {
                    std::cmp::Ordering::Less => u32::MAX,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                }
            }
            "wsprintfA" => self.shim_wsprintf_a(&args, &mut detail)?,
            "RegOpenKeyExA" => {
                if args[4] != 0 {
                    self.image.write_u32_va(args[4], 0)?;
                }
                detail = format!(
                    "registry key unavailable: {}",
                    self.read_optional_string(args[1])?
                );
                2
            }
            "RegQueryValueExA" => {
                if args[5] != 0 {
                    self.image.write_u32_va(args[5], 0)?;
                }
                detail = "registry value unavailable".to_string();
                2
            }
            "RegEnumKeyExA" | "RegEnumValueA" => {
                detail = "no registry entries".to_string();
                259
            }
            "RegCloseKey" | "RegDeleteKeyA" | "RegDeleteValueA" => 0,
            "RegCreateKeyExA" => {
                let handle = self.next_handle();
                if args[7] != 0 {
                    self.image.write_u32_va(args[7], handle)?;
                }
                if args[8] != 0 {
                    self.image.write_u32_va(args[8], 1)?;
                }
                detail = format!("virtual registry key handle 0x{handle:08X}");
                0
            }
            "RegSetValueExA" => 0,
            "CreateFileA" => self.shim_create_file(&args, &mut detail, step, eip)?,
            "ReadFile" => self.shim_read_file(&args, &mut detail, step, eip)?,
            "WriteFile" => self.shim_write_file(&args, &mut detail, step, eip)?,
            "CloseHandle" => self.shim_close_handle(&args, &mut detail, step, eip)?,
            "FindFirstFileA" => {
                detail = if let Some(path) = args
                    .first()
                    .copied()
                    .filter(|path| *path != 0)
                    .and_then(|path| self.image.read_c_string_va(path, 260).ok())
                {
                    format!("no virtual file match for {path:?}")
                } else {
                    "no virtual file match".to_string()
                };
                0xffff_ffff
            }
            "GetFileSize" => self.shim_get_file_size(&args, &mut detail, step, eip)?,
            "SetFilePointer" => self.shim_set_file_pointer(&args, &mut detail, step, eip)?,
            "GetFileTime" => {
                let file_time = self.virtual_utc_file_time();
                for ptr in args.iter().skip(1).copied().filter(|ptr| *ptr != 0) {
                    self.write_file_time(ptr, file_time)?;
                }
                detail = format!("returned virtual UTC file time 0x{file_time:016X}");
                1
            }
            "FileTimeToLocalFileTime" => {
                let file_time = self.read_file_time(args[0])?;
                let local_file_time = Self::local_file_time_from_utc_file_time(file_time);
                self.write_file_time(args[1], local_file_time)?;
                detail = format!(
                    "converted UTC file time 0x{file_time:016X} to KST local file time 0x{local_file_time:016X}"
                );
                1
            }
            "FileTimeToSystemTime" => {
                let file_time = self.read_file_time(args[0])?;
                let fields = Self::system_time_from_file_time(file_time);
                self.write_system_time_fields(args[1], fields)?;
                detail = format!("converted file time 0x{file_time:016X} to SYSTEMTIME");
                1
            }
            "GetLocalTime" => {
                self.write_local_time(args[0])?;
                detail = "returned virtual KST local time".to_string();
                0
            }
            "GetSystemTime" => {
                self.write_system_time(args[0])?;
                detail = "returned virtual UTC system time".to_string();
                0
            }
            "RegisterClassA" => self.shim_register_class(&args, &mut detail)?,
            "CreateWindowExA" => self.shim_create_window(&args, &mut detail)?,
            "ShowWindow" | "UpdateWindow" | "InvalidateRect" | "SetWindowPos" | "DeleteObject" => 1,
            "GetDC" => {
                let hdc = self.next_handle();
                self.runtime.dcs.insert(
                    hdc,
                    VirtualDc {
                        surface: None,
                        text_color: 0x00ff_ffff,
                        bk_mode: 1,
                        font: None,
                    },
                );
                detail = format!("virtual window DC 0x{hdc:08X}");
                hdc
            }
            "ReleaseDC" => {
                self.runtime.dcs.remove(&args[1]);
                1
            }
            "DeleteDC" => {
                self.runtime.dcs.remove(&args[0]);
                1
            }
            "CreateFontIndirectA" => {
                let handle = self.next_handle();
                let font = self.read_logfont(args[0])?;
                self.runtime.fonts.insert(handle, font);
                detail = format!(
                    "virtual font handle 0x{handle:08X} height={} width={} weight={}",
                    font.height, font.width, font.weight
                );
                handle
            }
            "SelectObject" => {
                let previous = self
                    .runtime
                    .dcs
                    .get(&args[0])
                    .and_then(|dc| dc.font)
                    .unwrap_or_else(|| self.next_handle());
                let is_font = self.runtime.fonts.contains_key(&args[1]);
                let dc = self.runtime.dcs.entry(args[0]).or_insert(VirtualDc {
                    surface: None,
                    text_color: 0x00ff_ffff,
                    bk_mode: 1,
                    font: None,
                });
                if is_font {
                    dc.font = Some(args[1]);
                    detail = format!(
                        "selected font 0x{:08X} into DC 0x{:08X}, previous=0x{previous:08X}",
                        args[1], args[0]
                    );
                } else {
                    dc.font = None;
                    detail = format!(
                        "selected non-font object 0x{:08X} into DC 0x{:08X}, previous=0x{previous:08X}",
                        args[1], args[0]
                    );
                }
                previous
            }
            "GetTextMetricsA" => {
                let metrics = args[1];
                let font = self.selected_font_for_dc(args[0]);
                let height = font.pixel_height();
                let width = font.pixel_width();
                let descent = (height / 4).max(1);
                let ascent = height.saturating_sub(descent);
                self.write_zeroes(metrics, 60)?;
                self.image.write_u32_va(metrics, height)?;
                self.image.write_u32_va(metrics + 4, ascent)?;
                self.image.write_u32_va(metrics + 8, descent)?;
                self.image.write_u32_va(metrics + 20, width)?;
                self.image
                    .write_u32_va(metrics + 24, width.saturating_mul(2))?;
                self.image.write_u32_va(metrics + 28, font.weight)?;
                detail = format!(
                    "returned virtual text metrics {}x{} weight={}",
                    width, height, font.weight
                );
                1
            }
            "SetBkMode" => {
                let dc = self.runtime.dcs.entry(args[0]).or_insert(VirtualDc {
                    surface: None,
                    text_color: 0x00ff_ffff,
                    bk_mode: 1,
                    font: None,
                });
                let previous = dc.bk_mode;
                dc.bk_mode = args[1];
                detail = format!("dc=0x{:08X} mode={}", args[0], args[1]);
                previous
            }
            "SetTextColor" => {
                let dc = self.runtime.dcs.entry(args[0]).or_insert(VirtualDc {
                    surface: None,
                    text_color: 0x00ff_ffff,
                    bk_mode: 1,
                    font: None,
                });
                let previous = dc.text_color;
                dc.text_color = args[1];
                detail = format!("dc=0x{:08X} color=0x{:06X}", args[0], args[1] & 0x00ff_ffff);
                previous
            }
            "TextOutA" => self.shim_text_out_a(&args, &mut detail, step, eip)?,
            "GetSystemPaletteEntries" => {
                let start = args[1];
                let count = args[2];
                let entries = args[3];
                if entries != 0 {
                    self.write_system_palette_entries(entries, start, count)?;
                }
                detail = format!("returned {count} virtual palette entries from {start}");
                count
            }
            "GetClientRect" => {
                let rect = args[1];
                self.image.write_u32_va(rect, 0)?;
                self.image.write_u32_va(rect + 4, 0)?;
                self.image.write_u32_va(rect + 8, 640)?;
                self.image.write_u32_va(rect + 12, 480)?;
                1
            }
            "GetCursorPos" => {
                let point = args[0];
                if point != 0 {
                    self.image.write_u32_va(point, 0)?;
                    self.image.write_u32_va(point + 4, 0)?;
                }
                detail = "cursor at virtual origin".to_string();
                1
            }
            "ScreenToClient" => {
                detail = format!("screen point unchanged for virtual hwnd 0x{:08X}", args[0]);
                1
            }
            "AdjustWindowRectEx" => 1,
            "GetSystemMetrics" => match args[0] {
                0 => 640,
                1 => 480,
                _ => 0,
            },
            "LoadIconA" | "LoadCursorA" => self.next_handle(),
            "MessageBoxA" => {
                let text = self.read_optional_string(args[1])?;
                detail = format!("messagebox text={text:?}");
                if args[3] == 5 { 2 } else { 1 }
            }
            "PeekMessageA" => self.shim_peek_message(&args, &mut detail)?,
            "GetMessageA" => match self.shim_get_message(&args, &mut detail)? {
                Some(result) => result,
                None => {
                    self.record_api_call(ApiCallEvent {
                        frame_counter: self.runtime.frame_counter,
                        step,
                        eip,
                        dll: thunk.dll.clone(),
                        name: thunk.name.clone(),
                        args,
                        result: 0,
                        stack_pop_bytes: 0,
                        detail,
                    });
                    return Ok(ApiShimResult::MessageWait {
                        step,
                        eip,
                        tick_count: self.runtime.tick_count,
                    });
                }
            },
            "SetWindowsHookExA" => {
                let handle = self.next_handle();
                detail = format!(
                    "virtual hook installed: id={}, proc=0x{:08X}, thread={}",
                    args[0], args[1], args[3]
                );
                handle
            }
            "CallNextHookEx" => 0,
            "UnhookWindowsHookEx" => 1,
            "TranslateMessage" => self.shim_translate_message(&args, &mut detail)?,
            "DispatchMessageA" => {
                deferred_call = self.shim_dispatch_message(&args, &mut detail)?;
                0
            }
            "SendMessageA" => {
                deferred_call =
                    self.deferred_window_proc_call(args[0], args[1], args[2], args[3], &mut detail);
                0
            }
            "PostMessageA" => self.shim_post_message(&args, &mut detail)?,
            "DefWindowProcA" => 0,
            "PostQuitMessage" => {
                self.runtime.message_queue.push(VirtualMessage {
                    hwnd: 0,
                    message: WM_QUIT,
                    wparam: args[0],
                    lparam: 0,
                    time: self.runtime.tick_count,
                    pt_x: 0,
                    pt_y: 0,
                });
                detail = format!("queued WM_QUIT exit_code={}", args[0]);
                0
            }
            "GetAsyncKeyState" => {
                let index = (args[0] & 0xff) as usize;
                let mut state = if self.runtime.keyboard_state[index] & 0x80 != 0 {
                    0x8000
                } else {
                    0
                };
                if self.runtime.async_key_pressed[index] {
                    state |= 0x0001;
                    self.runtime.async_key_pressed[index] = false;
                }
                detail = format!("vk=0x{:02X} state=0x{state:04X}", index);
                state
            }
            "GetKeyboardState" => {
                self.sync_virtual_controller_state()?;
                if args[0] != 0 {
                    let keyboard_state = self.runtime.keyboard_state;
                    self.image.write_bytes_va(args[0], &keyboard_state)?;
                }
                detail = format!("active keys: {}", self.active_key_summary());
                1
            }
            "DirectInputCreateA" => {
                let handle = self.next_handle();
                if args[2] != 0 {
                    self.image.write_u32_va(args[2], handle)?;
                }
                detail = format!("virtual DirectInput handle 0x{handle:08X}");
                0
            }
            "DirectSoundCreate" => {
                let handle = self.create_direct_sound_object()?;
                if args[1] != 0 {
                    self.image.write_u32_va(args[1], handle)?;
                }
                detail = format!("virtual DirectSound handle 0x{handle:08X}");
                0
            }
            "DirectDrawCreate" => {
                let handle = self.create_direct_draw_object()?;
                if args[1] != 0 {
                    self.image.write_u32_va(args[1], handle)?;
                }
                detail = format!("virtual DirectDraw handle 0x{handle:08X}");
                0
            }
            "MCIWndCreateA" => {
                detail = "deferred M4/M6 stub".to_string();
                0
            }
            _ => return Ok(ApiShimResult::Unsupported),
        };

        let stack_pop_bytes = if is_cdecl_api(&thunk.name) {
            0
        } else {
            (arg_count as u32) * 4
        };
        self.cpu.eax = result;
        self.cpu.esp = self.cpu.esp.wrapping_add(4 + stack_pop_bytes);
        self.cpu.eip = return_va;
        if deferred_call.is_none() {
            deferred_call = self.take_due_midi_stream_callback()?;
        }
        if let Some(call) = deferred_call {
            self.prepare_deferred_call(call.target, return_va, &call.args)?;
        }
        self.record_api_call(ApiCallEvent {
            frame_counter: self.runtime.frame_counter,
            step,
            eip,
            dll: thunk.dll.clone(),
            name: thunk.name.clone(),
            args,
            result,
            stack_pop_bytes,
            detail,
        });
        Ok(ApiShimResult::Handled)
    }

    fn prepare_midi_header(&mut self, header: u32) -> Result<()> {
        self.update_midi_header_flags(header, |flags| (flags | MHDR_PREPARED) & !MHDR_INQUEUE)
    }

    fn queue_midi_stream_header(
        &mut self,
        stream_handle: u32,
        header: u32,
    ) -> Result<MidiStreamHeaderTiming> {
        self.update_midi_header_flags(header, |flags| {
            (flags | MHDR_PREPARED | MHDR_INQUEUE | MHDR_ISSTRM) & !MHDR_DONE
        })?;
        let division = self.midi_time_division().max(1);
        let initial_tempo = self
            .runtime
            .midi_streams
            .get(&stream_handle)
            .map(|stream| stream.tempo)
            .unwrap_or(500_000);
        let timing = self.midi_stream_header_timing(header, division, initial_tempo);
        let due_tick = self.runtime.tick_count.wrapping_add(timing.duration_ms);
        let queued_frame = self.runtime.frame_counter;
        let stream_start_ms = {
            let stream =
                self.runtime
                    .midi_streams
                    .entry(stream_handle)
                    .or_insert(VirtualMidiStream {
                        callback: 0,
                        instance: 0,
                        flags: 0,
                        tempo: 500_000,
                        division,
                        pending: Vec::new(),
                        queued_until_ms: 0,
                        last_out_frame: 0,
                        last_done_frame: 0,
                    });
            let stream_start_ms = stream.queued_until_ms;
            stream.queued_until_ms = stream
                .queued_until_ms
                .saturating_add(timing.playback_duration_ms);
            stream.tempo = timing.ending_tempo;
            stream.division = division;
            stream.pending.push(MidiStreamCompletion {
                header,
                due_tick,
                queued_frame,
                duration_ms: timing.duration_ms,
                playback_duration_ms: timing.playback_duration_ms,
                byte_len: timing.byte_len,
                event_count: timing.event_count,
                tick_span: timing.tick_span,
            });
            stream.last_out_frame = queued_frame;
            stream_start_ms
        };
        self.emit_midi_stream_header_events(header, stream_start_ms, division, initial_tempo)?;
        Ok(timing)
    }

    fn take_due_midi_stream_callback(&mut self) -> Result<Option<DeferredCall>> {
        let now = self.runtime.tick_count;
        let Some((handle, pending_index)) =
            self.runtime
                .midi_streams
                .iter()
                .find_map(|(&handle, stream)| {
                    stream.due_pending_index(now).map(|index| (handle, index))
                })
        else {
            return Ok(None);
        };

        let Some(stream) = self.runtime.midi_streams.get_mut(&handle) else {
            return Ok(None);
        };
        let completion = stream.pending.remove(pending_index);
        stream.last_done_frame = self.runtime.frame_counter;
        let callback = stream.callback;
        let instance = stream.instance;
        let flags = stream.flags;

        self.complete_midi_stream_header(completion.header)?;
        if flags & CALLBACK_FUNCTION == CALLBACK_FUNCTION && callback != 0 {
            Ok(Some(DeferredCall {
                target: callback,
                args: vec![handle, MOM_DONE, instance, completion.header, 0],
            }))
        } else {
            Ok(None)
        }
    }

    fn reset_midi_stream_headers(&mut self, stream_handle: u32) -> Result<()> {
        let division = self.midi_time_division();
        if let Some(stream) = self.runtime.midi_streams.get_mut(&stream_handle) {
            let pending = std::mem::take(&mut stream.pending);
            stream.queued_until_ms = 0;
            stream.tempo = 500_000;
            stream.division = division;
            for completion in pending {
                self.complete_midi_stream_header(completion.header)?;
            }
            return Ok(());
        }

        let handles = self
            .runtime
            .midi_streams
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for handle in handles {
            if let Some(stream) = self.runtime.midi_streams.get_mut(&handle) {
                let pending = std::mem::take(&mut stream.pending);
                stream.queued_until_ms = 0;
                stream.tempo = 500_000;
                stream.division = division;
                for completion in pending {
                    self.complete_midi_stream_header(completion.header)?;
                }
            }
        }
        Ok(())
    }

    fn midi_stream_header_timing(
        &self,
        header: u32,
        division: u32,
        initial_tempo: u32,
    ) -> MidiStreamHeaderTiming {
        let Some(parsed) = read_midi_stream_header_events(&self.image, header, false)
            .ok()
            .flatten()
        else {
            return MidiStreamHeaderTiming::from_events(&[], 0, division, initial_tempo);
        };
        MidiStreamHeaderTiming::from_events(
            &parsed.events,
            parsed.byte_len,
            division,
            initial_tempo,
        )
    }

    fn complete_midi_stream_header(&mut self, header: u32) -> Result<()> {
        self.update_midi_header_flags(header, |flags| {
            (flags | MHDR_DONE | MHDR_PREPARED | MHDR_ISSTRM) & !MHDR_INQUEUE
        })
    }

    fn unprepare_midi_header(&mut self, header: u32) -> Result<()> {
        self.update_midi_header_flags(header, |flags| {
            (flags | MHDR_DONE) & !(MHDR_PREPARED | MHDR_INQUEUE | MHDR_ISSTRM)
        })
    }

    fn update_midi_header_flags(
        &mut self,
        header: u32,
        update: impl FnOnce(u32) -> u32,
    ) -> Result<()> {
        if header == 0 {
            return Ok(());
        }
        let flags_va = header.wrapping_add(MIDIHDR_FLAGS_OFFSET);
        let flags = self.image.read_u32_va(flags_va)?;
        self.image.write_u32_va(flags_va, update(flags))
    }

    fn emit_midi_short_event(
        &mut self,
        tick: u32,
        stream_time_ms: Option<u32>,
        status: u8,
        data1: u8,
        data2: u8,
        source: &'static str,
    ) {
        self.runtime.audio_events.push(AudioEvent::Midi {
            frame_counter: self.runtime.frame_counter,
            tick,
            stream_time_ms,
            division: self.midi_time_division(),
            status,
            channel: status & 0x0f,
            data1,
            data2,
            source,
        });
    }

    fn emit_midi_tempo_event(
        &mut self,
        tick: u32,
        stream_time_ms: Option<u32>,
        microseconds_per_quarter: u32,
    ) {
        self.runtime.audio_events.push(AudioEvent::Tempo {
            frame_counter: self.runtime.frame_counter,
            tick,
            stream_time_ms,
            division: self.midi_time_division(),
            microseconds_per_quarter,
        });
    }

    fn emit_midi_control_event(&mut self, action: &'static str) {
        self.runtime.audio_events.push(AudioEvent::Stream {
            frame_counter: self.runtime.frame_counter,
            action,
        });
    }

    fn emit_midi_reset_event(&mut self, reason: &'static str) {
        self.runtime.audio_events.push(AudioEvent::Reset {
            frame_counter: self.runtime.frame_counter,
            reason,
        });
    }

    fn write_midi_stream_event_from_sink(&mut self, event_va: u32) -> Result<(bool, String)> {
        let tick = self.image.read_u32_va(event_va)?;
        let previous_tick = self
            .image
            .read_u32_va(MIDI_STREAM_PREVIOUS_TICK_VA)
            .ok()
            .unwrap_or(0);
        let delta_ticks = tick.wrapping_sub(previous_tick);
        self.image
            .write_u32_va(MIDI_STREAM_PREVIOUS_TICK_VA, tick)?;

        let status = self.image.read_u8_va(event_va.wrapping_add(4))?;
        let sink_event = if status < 0xf0 {
            let data1 = self.image.read_u8_va(event_va.wrapping_add(5))?;
            let data2 = self.image.read_u8_va(event_va.wrapping_add(6))?;
            MidiSinkEvent::short(tick, status, data1, data2)
        } else if status == 0xff {
            let meta_type = self.image.read_u8_va(event_va.wrapping_add(5))?;
            if meta_type == 0x51 {
                let len = self.image.read_u32_va(event_va.wrapping_add(8))?;
                let data_va = self.image.read_u32_va(event_va.wrapping_add(0x0c))?;
                if len >= 3 && data_va != 0 {
                    let bytes = self.image.read_bytes_va(data_va, 3)?;
                    MidiSinkEvent::tempo(tick, [bytes[0], bytes[1], bytes[2]])
                } else {
                    MidiSinkEvent::ignored(tick, status)
                }
            } else {
                MidiSinkEvent::ignored(tick, status)
            }
        } else {
            MidiSinkEvent::ignored(tick, status)
        };

        let Some(record) = sink_event.record() else {
            return Ok((true, sink_event.written_detail(delta_ticks, 0)));
        };

        let Some(record_va) = self.allocate_midi_stream_event(previous_tick, 12, 12)? else {
            return Ok((false, sink_event.allocation_failure_detail()));
        };
        self.image.write_u32_va(record_va, delta_ticks)?;
        self.image.write_u32_va(record_va + 4, record.marker)?;
        self.image.write_u32_va(record_va + 8, record.event)?;
        Ok((true, sink_event.written_detail(delta_ticks, record_va)))
    }

    fn allocate_midi_stream_event(
        &mut self,
        base_tick: u32,
        byte_len: u32,
        required_len: u32,
    ) -> Result<Option<u32>> {
        let mut tail = self
            .image
            .read_u32_va(MIDI_STREAM_BLOCK_TAIL_VA)
            .ok()
            .unwrap_or(0);
        let stop = self
            .image
            .read_u32_va(MIDI_STREAM_BLOCK_STOP_VA)
            .ok()
            .unwrap_or(0);
        let (remaining_bytes, remaining_required) = if tail == 0 || (stop != 0 && tail == stop) {
            (0, 0)
        } else {
            let remaining_bytes = self.image.read_u32_va(tail + 0x0c).ok().unwrap_or(0);
            let remaining_required = self.image.read_u32_va(tail + 0x10).ok().unwrap_or(0);
            (remaining_bytes, remaining_required)
        };
        let allocation = plan_midi_stream_block_allocation(
            tail,
            stop,
            remaining_bytes,
            remaining_required,
            byte_len,
            required_len,
        );

        if allocation.needs_new_block {
            let block = self.alloc_heap(MIDI_STREAM_BLOCK_SIZE, 4)?;
            let data_start = block + 0x18;
            self.image.write_u32_va(block, data_start)?;
            self.image.write_u32_va(block + 0x04, base_tick)?;
            self.image.write_u32_va(block + 0x08, data_start)?;
            self.image
                .write_u32_va(block + 0x0c, MIDI_STREAM_BLOCK_PAYLOAD_SIZE)?;
            self.image
                .write_u32_va(block + 0x10, MIDI_STREAM_BLOCK_PAYLOAD_SIZE)?;
            self.image.write_u32_va(block + 0x14, 0)?;

            let head = self
                .image
                .read_u32_va(MIDI_STREAM_BLOCK_HEAD_VA)
                .ok()
                .unwrap_or(0);
            if head == 0 {
                self.image.write_u32_va(MIDI_STREAM_BLOCK_HEAD_VA, block)?;
            } else if tail != 0 {
                self.image.write_u32_va(tail + 0x14, block)?;
            }
            self.image.write_u32_va(MIDI_STREAM_BLOCK_TAIL_VA, block)?;
            tail = block;
        }

        let remaining_bytes = self.image.read_u32_va(tail + 0x0c).ok().unwrap_or(0);
        let remaining_required = self.image.read_u32_va(tail + 0x10).ok().unwrap_or(0);
        if remaining_bytes < allocation.aligned_byte_len
            || remaining_required < allocation.aligned_required_len
        {
            return Ok(None);
        }

        let record_va = self.image.read_u32_va(tail + 0x08)?;
        self.image.write_u32_va(
            tail + 0x08,
            record_va.wrapping_add(allocation.aligned_byte_len),
        )?;
        self.image
            .write_u32_va(tail + 0x0c, remaining_bytes - allocation.aligned_byte_len)?;
        self.image.write_u32_va(
            tail + 0x10,
            remaining_required - allocation.aligned_required_len,
        )?;
        Ok(Some(record_va))
    }

    fn emit_midi_stream_header_events(
        &mut self,
        header: u32,
        stream_start_ms: u32,
        division: u32,
        initial_tempo: u32,
    ) -> Result<()> {
        let Some(parsed) = read_midi_stream_header_events(&self.image, header, true)? else {
            return Ok(());
        };

        for scheduled in
            scheduled_midi_stream_events(&parsed.events, stream_start_ms, division, initial_tempo)
        {
            let event = scheduled.event;
            if let Some(microseconds_per_quarter) = midi_stream_tempo_value(event) {
                self.emit_midi_tempo_event(
                    scheduled.tick,
                    Some(scheduled.stream_time_ms),
                    microseconds_per_quarter,
                );
            } else if midi_stream_event_type(event) == 0 {
                let status = (scheduled.event & 0xff) as u8;
                if (0x80..0xf0).contains(&status) {
                    let data1 = ((scheduled.event >> 8) & 0xff) as u8;
                    let data2 = ((scheduled.event >> 16) & 0xff) as u8;
                    self.emit_midi_short_event(
                        scheduled.tick,
                        Some(scheduled.stream_time_ms),
                        status,
                        data1,
                        data2,
                        "stream",
                    );
                }
            }
        }

        Ok(())
    }

    fn capture_midi_stream_event(&self, event_va: u32) -> Option<String> {
        let tick = self.image.read_u32_va(event_va).ok()?;
        let status = self.image.read_u8_va(event_va.wrapping_add(4)).ok()?;
        if status < 0xf0 {
            let data1 = self.image.read_u8_va(event_va.wrapping_add(5)).ok()?;
            let data2 = self.image.read_u8_va(event_va.wrapping_add(6)).ok()?;
            return Some(MidiSinkEvent::short(tick, status, data1, data2).capture_detail());
        }

        if status == 0xff {
            let meta_type = self.image.read_u8_va(event_va.wrapping_add(5)).ok()?;
            if meta_type == 0x51 {
                let len = self.image.read_u32_va(event_va.wrapping_add(8)).ok()?;
                let data_va = self.image.read_u32_va(event_va.wrapping_add(0x0c)).ok()?;
                if len >= 3 && data_va != 0 {
                    let bytes = self.image.read_bytes_va(data_va, 3).ok()?;
                    return Some(
                        MidiSinkEvent::tempo(tick, [bytes[0], bytes[1], bytes[2]]).capture_detail(),
                    );
                }
            }
        }

        Some(MidiSinkEvent::ignored(tick, status).capture_detail())
    }

    fn midi_time_division(&self) -> u32 {
        self.image
            .read_u32_va(MIDI_TIME_DIVISION_VA)
            .ok()
            .filter(|division| *division != 0)
            .unwrap_or(120)
    }

    fn execute_com_stub(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
        stub: &ComStub,
    ) -> Result<StepResult> {
        let return_va = self.image.read_u32_va(self.cpu.esp)?;
        let args = (0..stub.arg_count)
            .map(|index| {
                self.image
                    .read_u32_va(self.cpu.esp + 4 + (index as u32) * 4)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut detail = String::from("handled");
        let result = match stub.action {
            ComAction::QueryInterface => {
                if args.len() >= 3 && args[2] != 0 {
                    self.image.write_u32_va(args[2], args[0])?;
                }
                let ref_count = self.add_ref_com_object(args[0]);
                detail = "query interface returned same virtual object".to_string();
                ref_count
            }
            ComAction::AddRef => self.add_ref_com_object(args[0]),
            ComAction::Release => {
                let ref_count = self.release_com_object(args[0]);
                detail = format!(
                    "released virtual COM object 0x{:08X}; refs={ref_count}",
                    args[0]
                );
                ref_count
            }
            ComAction::DirectDrawCreateClipper => {
                if args.len() >= 3 && args[2] != 0 {
                    let clipper = self.create_direct_draw_clipper_object()?;
                    self.image.write_u32_va(args[2], clipper)?;
                    detail = format!("virtual clipper object 0x{clipper:08X}");
                }
                0
            }
            ComAction::DirectDrawCreatePalette => {
                if args.len() >= 4 && args[3] != 0 {
                    let palette = self.create_direct_draw_palette_object()?;
                    if args[2] != 0 {
                        self.load_palette_entries(palette, 0, 256, args[2])?;
                    }
                    self.image.write_u32_va(args[3], palette)?;
                    detail = format!("virtual palette object 0x{palette:08X}");
                }
                0
            }
            ComAction::DirectDrawCreateSurface => {
                if args.len() >= 3 && args[2] != 0 {
                    let surface = self.create_direct_draw_surface_object(args[1])?;
                    self.image.write_u32_va(args[2], surface)?;
                    self.trace_surface_create(
                        surface,
                        step,
                        eip,
                        return_va,
                        args[1],
                        "DirectDrawCreateSurface",
                    );
                    if let Some(info) = self.runtime.surfaces.get(&surface) {
                        detail = format!(
                            "virtual surface object 0x{surface:08X}: {}x{}x{} pitch={} caps=0x{:08X} pixels=0x{:08X}",
                            info.width,
                            info.height,
                            info.bpp,
                            info.pitch,
                            info.caps,
                            info.memory_va
                        );
                    } else {
                        detail = format!("virtual surface object 0x{surface:08X}");
                    }
                }
                0
            }
            ComAction::DirectDrawSetCooperativeLevel => {
                let hwnd = args.get(1).copied().unwrap_or(0);
                let flags = args.get(2).copied().unwrap_or(0);
                detail =
                    format!("virtual cooperative level: hwnd=0x{hwnd:08X}, flags=0x{flags:08X}");
                0
            }
            ComAction::DirectDrawSetDisplayMode => {
                let width = args.get(1).copied().unwrap_or(0);
                let height = args.get(2).copied().unwrap_or(0);
                let bpp = args.get(3).copied().unwrap_or(0);
                if width != 0 {
                    self.runtime.display_width = width;
                }
                if height != 0 {
                    self.runtime.display_height = height;
                }
                if bpp != 0 {
                    self.runtime.display_bpp = bpp;
                }
                detail = format!("virtual display mode: {width}x{height}x{bpp}");
                0
            }
            ComAction::DirectSoundCreateSoundBuffer => {
                if args.len() >= 3 && args[2] != 0 {
                    let buffer = self.create_direct_sound_buffer_object(args[1])?;
                    self.image.write_u32_va(args[2], buffer)?;
                    if let Some(info) = self.runtime.sound_buffers.get(&buffer) {
                        detail = format!(
                            "virtual sound buffer 0x{buffer:08X}: bytes={} format={}ch/{}Hz/{}bit flags=0x{:08X}",
                            info.data.len(),
                            info.format.channels,
                            info.format.samples_per_sec,
                            info.format.bits_per_sample,
                            info.flags
                        );
                    } else {
                        detail = format!("virtual sound buffer 0x{buffer:08X}");
                    }
                }
                0
            }
            ComAction::DirectSoundSetCooperativeLevel => {
                let hwnd = args.get(1).copied().unwrap_or(0);
                let level = args.get(2).copied().unwrap_or(0);
                detail = format!(
                    "virtual DirectSound cooperative level hwnd=0x{hwnd:08X} level={level}"
                );
                0
            }
            ComAction::SoundBufferGetCaps => {
                if args.len() >= 2 && args[1] != 0 {
                    self.write_sound_buffer_caps(args[0], args[1])?;
                }
                detail = format!("sound buffer caps 0x{:08X}", args[0]);
                0
            }
            ComAction::SoundBufferGetCurrentPosition => {
                self.update_sound_buffer_playback(args[0]);
                let cursor = self
                    .runtime
                    .sound_buffers
                    .get(&args[0])
                    .map(|buffer| buffer.cursor)
                    .unwrap_or(0);
                if args.get(1).copied().unwrap_or(0) != 0 {
                    self.image.write_u32_va(args[1], cursor)?;
                }
                if args.get(2).copied().unwrap_or(0) != 0 {
                    let write_cursor = self
                        .runtime
                        .sound_buffers
                        .get(&args[0])
                        .map(|buffer| buffer.write_cursor_from(cursor))
                        .unwrap_or(cursor);
                    self.image.write_u32_va(args[2], write_cursor)?;
                }
                detail = format!("sound buffer cursor {cursor}");
                0
            }
            ComAction::SoundBufferGetFormat => {
                if args.len() >= 4 {
                    self.write_sound_format_for_buffer(args[0], args[1], args[2], args[3])?;
                }
                detail = format!("sound buffer format 0x{:08X}", args[0]);
                0
            }
            ComAction::SoundBufferGetStatus => {
                let status = self.sound_buffer_status(args[0]);
                if args.get(1).copied().unwrap_or(0) != 0 {
                    self.image.write_u32_va(args[1], status)?;
                }
                detail = format!("sound buffer status 0x{status:08X} for 0x{:08X}", args[0]);
                0
            }
            ComAction::SoundBufferLock => {
                detail = self.lock_sound_buffer(&args)?;
                0
            }
            ComAction::SoundBufferPlay => {
                let flags = args.get(3).copied().unwrap_or(0);
                detail = self.play_sound_buffer(args[0], flags)?;
                0
            }
            ComAction::SoundBufferSetCurrentPosition => {
                let object = args[0];
                let position = args.get(1).copied().unwrap_or(0);
                if let Some(buffer) = self.runtime.sound_buffers.get_mut(&object) {
                    buffer.set_current_position(position, self.runtime.tick_count);
                }
                detail = format!("sound buffer current position {position}");
                0
            }
            ComAction::SoundBufferSetFormat => {
                if args.len() >= 2 && args[1] != 0 {
                    let format = self.read_sound_format(args[1])?;
                    if let Some(buffer) = self.runtime.sound_buffers.get_mut(&args[0]) {
                        buffer.format = format.clone();
                        buffer.invalidate_pcm_upload();
                    }
                    detail = format!(
                        "sound buffer format set {}ch/{}Hz/{}bit",
                        format.channels, format.samples_per_sec, format.bits_per_sample
                    );
                }
                0
            }
            ComAction::SoundBufferSetVolume => {
                let volume = args.get(1).copied().unwrap_or(0) as i32;
                if let Some(buffer) = self.runtime.sound_buffers.get_mut(&args[0]) {
                    buffer.volume = volume;
                }
                detail = format!("sound buffer volume {volume}");
                0
            }
            ComAction::SoundBufferSetPan => {
                let pan = args.get(1).copied().unwrap_or(0) as i32;
                if let Some(buffer) = self.runtime.sound_buffers.get_mut(&args[0]) {
                    buffer.pan = pan;
                }
                detail = format!("sound buffer pan {pan}");
                0
            }
            ComAction::SoundBufferSetFrequency => {
                let frequency = args.get(1).copied().unwrap_or(0);
                if let Some(buffer) = self.runtime.sound_buffers.get_mut(&args[0]) {
                    buffer.frequency = frequency;
                    buffer.invalidate_pcm_upload();
                }
                detail = format!("sound buffer frequency {frequency}");
                0
            }
            ComAction::SoundBufferStop => {
                self.stop_sound_buffer(args[0]);
                detail = format!("sound buffer stop 0x{:08X}", args[0]);
                0
            }
            ComAction::SoundBufferUnlock => {
                detail = self.unlock_sound_buffer(&args)?;
                0
            }
            ComAction::SoundBufferRestore => {
                detail = format!("sound buffer restore 0x{:08X}", args[0]);
                0
            }
            ComAction::SurfaceBlt => {
                let dst = args.first().copied().unwrap_or(0);
                let dst_rect = args.get(1).copied().unwrap_or(0);
                let src = args.get(2).copied().unwrap_or(0);
                let src_rect = args.get(3).copied().unwrap_or(0);
                let flags = args.get(4).copied().unwrap_or(0);
                let fx = args.get(5).copied().unwrap_or(0);
                if flags & DDBLT_COLORFILL != 0 {
                    let fill = if fx != 0 {
                        self.image.read_u32_va(fx + 0x50).unwrap_or(0)
                    } else {
                        0
                    };
                    let dst_rect_label = self.surface_rect_debug_label(dst, dst_rect);
                    self.fill_surface_rect(dst, dst_rect, fill)?;
                    detail = format!(
                        "color fill surface 0x{dst:08X} dstRect={dst_rect_label} with 0x{fill:08X} flags=0x{flags:08X}"
                    );
                } else if src != 0 {
                    let override_key = self.read_bltfx_src_color_key(flags, fx);
                    let dst_rect_label = self.surface_rect_debug_label(dst, dst_rect);
                    let src_rect_label = self.surface_rect_debug_label(src, src_rect);
                    self.copy_surface_rect(dst, dst_rect, src, src_rect, flags, override_key)?;
                    detail = format!(
                        "copied surface 0x{src:08X} srcRect={src_rect_label} -> 0x{dst:08X} dstRect={dst_rect_label} flags=0x{flags:08X} {}",
                        self.copy_color_key_detail(src, flags, override_key)
                    );
                }
                0
            }
            ComAction::SurfaceBltFast => {
                let dst = args.first().copied().unwrap_or(0);
                let x = args.get(1).copied().unwrap_or(0);
                let y = args.get(2).copied().unwrap_or(0);
                let src = args.get(3).copied().unwrap_or(0);
                let src_rect = args.get(4).copied().unwrap_or(0);
                let flags = args.get(5).copied().unwrap_or(0);
                let copied_src_rect =
                    self.copy_surface_rect_to_resolved(dst, x, y, src, src_rect, flags, None)?;
                detail = format!(
                    "bltfast caller=0x{return_va:08X} surface 0x{src:08X} srcRect={} -> 0x{dst:08X} at {x},{y} flags=0x{flags:08X} {}",
                    copied_src_rect.debug_label(),
                    self.fast_color_key_detail(src, flags, None)
                );
                0
            }
            ComAction::SurfaceFlip => {
                self.advance_frame(FRAME_ADVANCE_FLIP);
                let object = args.first().copied().unwrap_or(0);
                if self.flip_surface(object)? {
                    detail = format!(
                        "virtual flip frame {} copied attached backbuffer",
                        self.runtime.frame_counter
                    );
                } else {
                    detail = format!("virtual flip frame {}", self.runtime.frame_counter);
                }
                0
            }
            ComAction::SurfaceGetAttachedSurface => {
                if args.len() >= 3 && args[2] != 0 {
                    let surface = self.create_attached_surface_object(args[0])?;
                    self.image.write_u32_va(args[2], surface)?;
                    self.trace_surface_create(
                        surface,
                        step,
                        eip,
                        return_va,
                        args[1],
                        "SurfaceGetAttachedSurface",
                    );
                    detail = format!("virtual attached surface 0x{surface:08X}");
                }
                0
            }
            ComAction::SurfaceGetDc => {
                if args.len() >= 2 && args[1] != 0 {
                    let hdc = self.next_handle();
                    self.runtime.dcs.insert(
                        hdc,
                        VirtualDc {
                            surface: Some(args[0]),
                            text_color: 0x00ff_ffff,
                            bk_mode: 1,
                            font: None,
                        },
                    );
                    self.image.write_u32_va(args[1], hdc)?;
                    detail = format!("virtual surface DC 0x{hdc:08X} for 0x{:08X}", args[0]);
                }
                0
            }
            ComAction::SurfaceGetSurfaceDesc => {
                if args.len() >= 2 && args[1] != 0 {
                    self.write_surface_desc_for_object(args[0], args[1], None)?;
                    if let Some(info) = self.runtime.surfaces.get(&args[0]) {
                        detail = format!(
                            "surface desc {}x{}x{} pitch={} pixels=0x{:08X}",
                            info.width, info.height, info.bpp, info.pitch, info.memory_va
                        );
                    }
                }
                0
            }
            ComAction::SurfaceLock => {
                if args.len() >= 3 && args[2] != 0 {
                    let rect = args.get(1).copied().unwrap_or(0);
                    self.write_surface_desc_for_object(args[0], args[2], Some(rect))?;
                    detail = format!("locked surface 0x{:08X}", args[0]);
                }
                0
            }
            ComAction::SurfaceReleaseDc => {
                if args.len() >= 2 {
                    self.runtime.dcs.remove(&args[1]);
                    detail = format!("released surface DC 0x{:08X}", args[1]);
                }
                0
            }
            ComAction::SurfaceSetColorKey => {
                let object = args.first().copied().unwrap_or(0);
                let flags = args.get(1).copied().unwrap_or(0);
                let key_ptr = args.get(2).copied().unwrap_or(0);
                if flags & DDCKEY_SRCBLT != 0 && key_ptr != 0 {
                    let low = self.image.read_u32_va(key_ptr)?;
                    let high = self.image.read_u32_va(key_ptr + 4)?;
                    let key = SurfaceColorKey { low, high };
                    if let Some(surface) = self.runtime.surfaces.get_mut(&object) {
                        surface.source_color_key = Some(key);
                    }
                    self.trace_surface_colorkey(object, key, step, eip, return_va);
                    detail = format!("source color key surface 0x{object:08X}: {low}..{high}");
                } else {
                    detail = format!("ignored color key flags=0x{flags:08X} ptr=0x{key_ptr:08X}");
                }
                0
            }
            ComAction::SurfaceSetPalette => {
                if args.len() >= 2 {
                    if let Some(surface) = self.runtime.surfaces.get_mut(&args[0]) {
                        surface.palette = Some(args[1]);
                    }
                    self.trace_surface_palette(args[0], args[1], step, eip, return_va);
                    detail = format!("surface palette set to 0x{:08X}", args[1]);
                }
                0
            }
            ComAction::SurfaceUnlock => {
                let mut dirty_rect = None;
                if let Some(surface) = self.runtime.surfaces.get_mut(&args[0]) {
                    dirty_rect = Some(SurfaceRect {
                        left: 0,
                        top: 0,
                        right: surface.width,
                        bottom: surface.height,
                    });
                    surface.dirty = Some(SurfaceRect {
                        left: 0,
                        top: 0,
                        right: surface.width,
                        bottom: surface.height,
                    });
                }
                if let Some(rect) = dirty_rect {
                    self.remove_text_draws_in_rect(args[0], rect, TextRemovalMode::Intersecting);
                    self.trace_surface_upload(
                        args[0],
                        rect,
                        step,
                        eip,
                        return_va,
                        "SurfaceUnlock",
                        None,
                    );
                }
                detail = format!("unlocked surface 0x{:08X}", args[0]);
                0
            }
            ComAction::PaletteSetEntries => {
                let count = args.get(3).copied().unwrap_or(0);
                if args.len() >= 5 {
                    let start = args[2];
                    let entries = args[4];
                    if entries != 0 {
                        self.load_palette_entries(args[0], start, count, entries)?;
                    }
                    detail = format!("accepted {count} virtual palette entries from {start}");
                } else {
                    detail = format!("accepted {count} virtual palette entries");
                }
                0
            }
            ComAction::Noop => 0,
        };
        let esp_before = self.cpu.esp;
        let stack_pop_bytes = (stub.arg_count as u32) * 4;
        self.cpu.eax = result;
        self.cpu.esp = self.cpu.esp.wrapping_add(4 + stack_pop_bytes);
        self.cpu.eip = return_va;
        self.record_api_call(ApiCallEvent {
            frame_counter: self.runtime.frame_counter,
            step,
            eip,
            dll: Self::com_stub_dll(stub.interface.as_str()).to_string(),
            name: format!("{}::{}", stub.interface, stub.method),
            args,
            result,
            stack_pop_bytes,
            detail,
        });
        let instruction = if self.options.record_events {
            format!(
                "com {}::{}() => 0x{result:08X}",
                stub.interface, stub.method
            )
        } else {
            String::new()
        };
        let stack = if self.options.record_events {
            Some(StackEffect {
                action: "stdcall-ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            })
        } else {
            None
        };
        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            instruction,
            registers_before,
            stack,
        )?))
    }

    fn record_api_call(&mut self, call: ApiCallEvent) {
        self.trace_api_call(&call);
        if !self.options.record_api_calls {
            return;
        }
        if !self.options.record_events && Self::is_debug_polling_api_call(&call) {
            return;
        }
        if Self::is_audio_api_call(&call) {
            self.runtime.audio_api_calls.push(call.clone());
            if self.runtime.audio_api_calls.len()
                > RECENT_AUDIO_API_CALL_DEBUG_LIMIT + API_CALL_DRAIN_BATCH
            {
                let keep_from =
                    self.runtime.audio_api_calls.len() - RECENT_AUDIO_API_CALL_DEBUG_LIMIT;
                self.runtime.audio_api_calls.drain(0..keep_from);
            }
        }
        self.runtime.api_calls.push(call);
        if !self.options.record_events
            && self.runtime.api_calls.len() > API_CALL_RETAIN_LIMIT + API_CALL_DRAIN_BATCH
        {
            let keep_from = self.runtime.api_calls.len() - API_CALL_RETAIN_LIMIT;
            self.runtime.api_calls.drain(0..keep_from);
        }
    }

    fn trace_api_call(&mut self, call: &ApiCallEvent) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let event = if call.dll == "DDRAW-COM"
            && (call.name.ends_with("::Blt")
                || call.name.ends_with("::BltFast")
                || call.name.ends_with("::Flip"))
        {
            "draw-surface"
        } else if call.name == "TextOutA" {
            "text-api"
        } else if Self::is_audio_api_call(call) {
            "sound-api"
        } else if call.detail.contains("archive resource") || call.detail.contains("resource") {
            "resource-api"
        } else {
            return;
        };
        let mut state = BTreeMap::new();
        let source_handle = trace_api_source_handle(call);
        let destination_handle = trace_api_destination_handle(call);
        if call.name.ends_with("::BltFast") && call.args.len() >= 6 {
            state.insert("x".to_string(), call.args[1].to_string());
            state.insert("y".to_string(), call.args[2].to_string());
            state.insert("src_rect_ptr".to_string(), hex32(call.args[4]));
            state.insert("flags".to_string(), hex32(call.args[5]));
        } else if call.name.ends_with("::Blt") && call.args.len() >= 5 {
            state.insert("dst_rect_ptr".to_string(), hex32(call.args[1]));
            state.insert("src_rect_ptr".to_string(), hex32(call.args[3]));
            state.insert("flags".to_string(), hex32(call.args[4]));
        }
        if let Some(source) = source_handle {
            self.append_surface_trace_state(&mut state, "source", source, false);
        }
        if let Some(destination) = destination_handle {
            self.append_surface_trace_state(&mut state, "destination", destination, false);
        }
        self.trace_emit(RuntimeTraceEvent {
            event: event.to_string(),
            pc: Some(hex32(call.eip)),
            dll: Some(call.dll.clone()),
            name: Some(call.name.clone()),
            args: call.args.iter().copied().map(hex32).collect(),
            result: Some(hex32(call.result)),
            source: trace_api_source(call),
            destination: trace_api_destination(call),
            source_label: source_handle.and_then(|surface| self.surface_trace_label(surface)),
            destination_label: destination_handle
                .and_then(|surface| self.surface_trace_label(surface)),
            source_resource_name: source_handle
                .and_then(|surface| self.surface_resource_name(surface)),
            destination_resource_name: destination_handle
                .and_then(|surface| self.surface_resource_name(surface)),
            source_surface_size: source_handle
                .and_then(|surface| self.surface_size_string(surface)),
            destination_surface_size: destination_handle
                .and_then(|surface| self.surface_size_string(surface)),
            detail: Some(call.detail.clone()),
            state,
            ..self.trace_event_base(call.step, call.eip)
        });
        if event == "draw-surface" {
            self.trace_probe_draw_surface(call, source_handle, destination_handle);
        }
    }

    fn trace_probe_draw_surface(
        &mut self,
        call: &ApiCallEvent,
        source_handle: Option<u32>,
        destination_handle: Option<u32>,
    ) {
        if !self.runtime.tracer.probe_enabled || !call.name.ends_with("::BltFast") {
            return;
        }
        let (Some(source_handle), Some(destination_handle)) = (source_handle, destination_handle)
        else {
            return;
        };
        let Some(source_resource_name) = self.surface_resource_name(source_handle) else {
            return;
        };
        if source_resource_name != "01234567.cns"
            && source_resource_name != "num.cns"
            && source_resource_name != "status.cns"
        {
            return;
        }
        if call.args.len() < 6 {
            return;
        }
        let x = call.args[1];
        let y = call.args[2];
        let src_rect_ptr = call.args[4];
        let Some(source_bounds) = self
            .runtime
            .surfaces
            .get(&source_handle)
            .map(|surface| surface.bounds())
        else {
            return;
        };
        let Some(src_rect) = (src_rect_ptr != 0)
            .then(|| self.read_rect(src_rect_ptr, source_bounds).ok())
            .flatten()
            .or_else(|| trace_api_detail_src_rect(&call.detail))
        else {
            return;
        };
        let Some((probe_kind, mut state)) =
            self.trace_probe_stat_draw_state(&source_resource_name, x, y, src_rect)
        else {
            return;
        };
        let probe_label = self
            .runtime
            .tracer
            .probe_label
            .as_deref()
            .unwrap_or("probe")
            .to_string();
        state.insert("probe".to_string(), probe_label.clone());
        state.insert("probe_kind".to_string(), probe_kind.to_string());
        state.insert("x".to_string(), x.to_string());
        state.insert("y".to_string(), y.to_string());
        state.insert("src_rect".to_string(), src_rect.debug_label());
        state.insert("src_rect_ptr".to_string(), hex32(src_rect_ptr));
        state.insert("flags".to_string(), hex32(call.args[5]));
        self.append_surface_trace_state(&mut state, "source", source_handle, false);
        self.append_surface_trace_state(&mut state, "destination", destination_handle, false);
        self.append_trace_probe_context(&mut state);
        self.trace_emit(RuntimeTraceEvent {
            event: "probe-draw-stat".to_string(),
            pc: Some(hex32(call.eip)),
            caller: trace_api_detail_caller(&call.detail).map(hex32),
            dll: Some(call.dll.clone()),
            name: Some(call.name.clone()),
            args: call.args.iter().copied().map(hex32).collect(),
            result: Some(hex32(call.result)),
            source: Some(hex32(source_handle)),
            destination: Some(hex32(destination_handle)),
            source_label: self.surface_trace_label(source_handle),
            destination_label: self.surface_trace_label(destination_handle),
            source_resource_name: Some(source_resource_name.clone()),
            destination_resource_name: self.surface_resource_name(destination_handle),
            source_surface_size: self.surface_size_string(source_handle),
            destination_surface_size: self.surface_size_string(destination_handle),
            rect: Some(src_rect.debug_label()),
            detail: Some(format!(
                "{probe_kind} from {source_resource_name} at ({x},{y}) during probe {probe_label}"
            )),
            state,
            ..self.trace_event_base(call.step, call.eip)
        });
    }

    fn trace_probe_stat_draw_state(
        &self,
        resource_name: &str,
        x: u32,
        y: u32,
        src_rect: SurfaceRect,
    ) -> Option<(&'static str, BTreeMap<String, String>)> {
        if !self.trace_probe_is_stat_draw_area(x, y) {
            return None;
        }
        let mut state = BTreeMap::new();
        if resource_name == "01234567.cns" {
            let width = src_rect.right.saturating_sub(src_rect.left);
            let height = src_rect.bottom.saturating_sub(src_rect.top);
            if src_rect.top == 0 && width <= 16 && height <= 16 {
                let digit = (src_rect.left / 8).min(9);
                state.insert("digit".to_string(), digit.to_string());
                state.insert(
                    "stat_slot".to_string(),
                    self.trace_probe_stat_slot(x, y).to_string(),
                );
                return Some(("digit", state));
            }
        }
        if resource_name == "num.cns" {
            let width = src_rect.right.saturating_sub(src_rect.left);
            let height = src_rect.bottom.saturating_sub(src_rect.top);
            if src_rect.left.is_multiple_of(16) && width <= 16 && height <= 16 {
                let digit = (src_rect.left / 16).min(9);
                state.insert("digit".to_string(), digit.to_string());
                state.insert("digit_row".to_string(), (src_rect.top / 16).to_string());
                state.insert(
                    "stat_slot".to_string(),
                    self.trace_probe_stat_slot(x, y).to_string(),
                );
                return Some(("digit", state));
            }
        }
        if resource_name == "status.cns" {
            let width = src_rect.right.saturating_sub(src_rect.left);
            let height = src_rect.bottom.saturating_sub(src_rect.top);
            state.insert("gauge_width".to_string(), width.to_string());
            state.insert("gauge_height".to_string(), height.to_string());
            state.insert(
                "stat_slot".to_string(),
                self.trace_probe_stat_slot(x, y).to_string(),
            );
            return Some(("gauge", state));
        }
        None
    }

    fn trace_probe_is_stat_draw_area(&self, x: u32, y: u32) -> bool {
        (360..=456).contains(&y) && (120..=640).contains(&x)
    }

    fn trace_probe_stat_slot(&self, x: u32, y: u32) -> &'static str {
        if (368..=432).contains(&y) && x >= 536 {
            return "enemy-hp";
        }
        if (376..=400).contains(&y) {
            if (128..=216).contains(&x) {
                return "party-hp";
            }
            if (224..=312).contains(&x) {
                return "party-mp";
            }
            if (320..=408).contains(&x) {
                return "party-exp";
            }
        }
        "status-ui"
    }

    fn append_trace_probe_context(&self, state: &mut BTreeMap<String, String>) {
        let cpu = self.cpu;
        state.insert("cpu_eax".to_string(), hex32(cpu.eax));
        state.insert("cpu_ebx".to_string(), hex32(cpu.ebx));
        state.insert("cpu_ecx".to_string(), hex32(cpu.ecx));
        state.insert("cpu_edx".to_string(), hex32(cpu.edx));
        state.insert("cpu_esi".to_string(), hex32(cpu.esi));
        state.insert("cpu_edi".to_string(), hex32(cpu.edi));
        state.insert("cpu_ebp".to_string(), hex32(cpu.ebp));
        state.insert("cpu_esp".to_string(), hex32(cpu.esp));
        state.insert("cpu_eip".to_string(), hex32(cpu.eip));
        state.insert("cpu_eflags".to_string(), hex32(cpu.eflags));
        for index in 0..8u32 {
            if let Ok(value) = self.image.read_u32_va(cpu.esp + index * 4) {
                state.insert(format!("stack_{index}"), hex32(value));
            }
        }
        for watch in TRACE_ABSOLUTE_WATCHES {
            if let Ok(bytes) = self.image.read_bytes_va(watch.address, watch.width) {
                state.insert(format!("watch_{}", watch.symbol), hex_bytes(&bytes));
            }
        }
        for index in 0..16u32 {
            let object = self
                .image
                .read_u32_va(0x0059_DD70 + index * 4)
                .ok()
                .unwrap_or(0);
            if object == 0 {
                continue;
            }
            state.insert(format!("object_{index}_ptr"), hex32(object));
            for field in TRACE_OBJECT_FIELDS {
                let value = match field.width {
                    1 => self
                        .image
                        .read_u8_va(object + field.offset)
                        .ok()
                        .map(u32::from),
                    2 => self
                        .image
                        .read_u16_va(object + field.offset)
                        .ok()
                        .map(u32::from),
                    4 => self.image.read_u32_va(object + field.offset).ok(),
                    _ => None,
                };
                if let Some(value) = value {
                    state.insert(format!("object_{index}_{}", field.name), hex32(value));
                }
            }
        }
    }

    fn trace_surface_create(
        &mut self,
        surface_handle: u32,
        step: usize,
        eip: u32,
        caller: u32,
        desc_va: u32,
        reason: &str,
    ) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let Some(surface) = self.runtime.surfaces.get(&surface_handle) else {
            return;
        };
        let mut state = self.surface_trace_state(surface_handle, true);
        state.insert("desc_ptr".to_string(), hex32(desc_va));
        state.insert("memory_va".to_string(), hex32(surface.memory_va));
        state.insert("pitch".to_string(), surface.pitch.to_string());
        state.insert("bpp".to_string(), surface.bpp.to_string());
        state.insert("caps".to_string(), hex32(surface.caps));
        state.insert("desc_flags".to_string(), hex32(surface.desc_flags));
        state.insert("reason".to_string(), reason.to_string());
        self.trace_emit(RuntimeTraceEvent {
            event: "surface-create".to_string(),
            pc: Some(hex32(eip)),
            caller: Some(hex32(caller)),
            surface_handle: Some(hex32(surface_handle)),
            returned_handle: Some(hex32(surface_handle)),
            image_width: Some(surface.width),
            image_height: Some(surface.height),
            byte_length: surface.pixel_len().ok(),
            detail: Some(format!(
                "{reason} surface 0x{surface_handle:08X}: {}x{}x{} pitch={} caps=0x{:08X}",
                surface.width, surface.height, surface.bpp, surface.pitch, surface.caps
            )),
            state,
            ..self.trace_event_base(step, eip)
        });
    }

    fn trace_surface_inventory(&mut self, step: usize, eip: u32) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let surfaces = self.runtime.surfaces.keys().copied().collect::<Vec<_>>();
        for surface_handle in surfaces {
            let Some(surface) = self.runtime.surfaces.get(&surface_handle).cloned() else {
                continue;
            };
            let mut state = self.surface_trace_state(surface_handle, true);
            state.insert("reason".to_string(), "trace-start-inventory".to_string());
            self.trace_emit(RuntimeTraceEvent {
                event: "surface-snapshot".to_string(),
                pc: Some(hex32(eip)),
                surface_handle: Some(hex32(surface_handle)),
                source_label: self.surface_trace_label(surface_handle),
                source_resource_name: self.surface_resource_name(surface_handle),
                source_surface_size: self.surface_size_string(surface_handle),
                image_width: Some(surface.width),
                image_height: Some(surface.height),
                color_key: Some(Self::surface_color_key_label(surface.source_color_key)),
                pixel_hash: self.surface_pixel_hash(surface_handle),
                palette_hash: self.surface_palette_hash(surface_handle),
                byte_length: surface.pixel_len().ok(),
                notes: Some("existing surface at trace start".to_string()),
                state,
                ..self.trace_event_base(step, eip)
            });
        }

        let labels = self
            .runtime
            .surface_labels
            .iter()
            .map(|(&surface, label)| (surface, label.clone()))
            .collect::<Vec<_>>();
        for (surface_handle, label) in labels {
            let Some(surface) = self.runtime.surfaces.get(&surface_handle).cloned() else {
                continue;
            };
            let mut state = self.surface_trace_state(surface_handle, true);
            if let Some(path) = &label.archive_path {
                state.insert("archive_path".to_string(), path.clone());
            }
            if let Some(size) = label.archive_size {
                state.insert("archive_size".to_string(), size.to_string());
            }
            if let Some(start) = label.source_start {
                state.insert("source_memory_start".to_string(), hex32(start));
            }
            if let Some(end) = label.source_end {
                state.insert("source_memory_end".to_string(), hex32(end));
            }
            state.insert("reason".to_string(), "trace-start-inventory".to_string());
            self.trace_emit(RuntimeTraceEvent {
                event: "resource-surface-label".to_string(),
                pc: Some(hex32(eip)),
                surface_handle: Some(hex32(surface_handle)),
                source_label: Some(label.resource_name.clone()),
                source_resource_name: Some(label.resource_name.clone()),
                source_surface_size: self.surface_size_string(surface_handle),
                resource_name: Some(label.resource_name),
                resource_type: Some(label.resource_type),
                resource_slot: label.resource_slot,
                archive_offset: label.archive_offset.map(hex32),
                image_width: Some(surface.width),
                image_height: Some(surface.height),
                color_key: Some(Self::surface_color_key_label(surface.source_color_key)),
                pixel_hash: label
                    .pixel_hash
                    .clone()
                    .or_else(|| self.surface_pixel_hash(surface_handle)),
                palette_hash: label
                    .palette_hash
                    .clone()
                    .or_else(|| self.surface_palette_hash(surface_handle)),
                notes: Some("existing surface label at trace start".to_string()),
                state,
                ..self.trace_event_base(step, eip)
            });
        }
    }

    fn trace_surface_colorkey(
        &mut self,
        surface_handle: u32,
        key: SurfaceColorKey,
        step: usize,
        eip: u32,
        caller: u32,
    ) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let mut state = self.surface_trace_state(surface_handle, false);
        state.insert("low".to_string(), key.low.to_string());
        state.insert("high".to_string(), key.high.to_string());
        self.trace_emit(RuntimeTraceEvent {
            event: "surface-colorkey".to_string(),
            pc: Some(hex32(eip)),
            caller: Some(hex32(caller)),
            surface_handle: Some(hex32(surface_handle)),
            color_key: Some(Self::surface_color_key_label(Some(key))),
            source_label: self.surface_trace_label(surface_handle),
            source_resource_name: self.surface_resource_name(surface_handle),
            detail: Some(format!(
                "source color key surface 0x{surface_handle:08X}: {}..{}",
                key.low, key.high
            )),
            state,
            ..self.trace_event_base(step, eip)
        });
    }

    fn trace_surface_palette(
        &mut self,
        surface_handle: u32,
        palette_handle: u32,
        step: usize,
        eip: u32,
        caller: u32,
    ) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let mut state = self.surface_trace_state(surface_handle, false);
        state.insert("palette_handle".to_string(), hex32(palette_handle));
        self.trace_emit(RuntimeTraceEvent {
            event: "surface-palette".to_string(),
            pc: Some(hex32(eip)),
            caller: Some(hex32(caller)),
            surface_handle: Some(hex32(surface_handle)),
            palette_hash: self.surface_palette_hash(surface_handle),
            source_label: self.surface_trace_label(surface_handle),
            source_resource_name: self.surface_resource_name(surface_handle),
            detail: Some(format!(
                "surface 0x{surface_handle:08X} palette set to 0x{palette_handle:08X}"
            )),
            state,
            ..self.trace_event_base(step, eip)
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_surface_upload(
        &mut self,
        surface_handle: u32,
        rect: SurfaceRect,
        step: usize,
        eip: u32,
        caller: u32,
        reason: &str,
        resource: Option<&ResourceMemoryRange>,
    ) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let Some(surface) = self.runtime.surfaces.get(&surface_handle) else {
            return;
        };
        let mut state = self.surface_trace_state(surface_handle, true);
        state.insert("reason".to_string(), reason.to_string());
        if let Some(resource) = resource {
            state.insert("resource_memory_start".to_string(), hex32(resource.start));
            state.insert("resource_memory_end".to_string(), hex32(resource.end));
        }
        self.trace_emit(RuntimeTraceEvent {
            event: "surface-upload".to_string(),
            pc: Some(hex32(eip)),
            caller: Some(hex32(caller)),
            surface_handle: Some(hex32(surface_handle)),
            source_label: self.surface_trace_label(surface_handle),
            source_resource_name: self.surface_resource_name(surface_handle),
            source_surface_size: self.surface_size_string(surface_handle),
            resource_name: resource
                .map(|resource| resource.resource_name.clone())
                .or_else(|| self.surface_resource_name(surface_handle)),
            resource_type: resource
                .map(|resource| resource.resource_type.clone())
                .or_else(|| self.surface_resource_type(surface_handle)),
            archive_offset: resource
                .and_then(|resource| resource.archive_offset)
                .map(hex32),
            image_width: Some(surface.width),
            image_height: Some(surface.height),
            color_key: Some(Self::surface_color_key_label(surface.source_color_key)),
            pixel_hash: self.surface_pixel_hash(surface_handle),
            palette_hash: self.surface_palette_hash(surface_handle),
            byte_length: surface.pixel_len().ok(),
            write_rect: Some(rect.debug_label()),
            detail: Some(format!(
                "{reason} uploaded surface 0x{surface_handle:08X} rect={}",
                rect.debug_label()
            )),
            state,
            ..self.trace_event_base(step, eip)
        });
    }

    fn trace_resource_memory_event(
        &mut self,
        event: &str,
        range: &ResourceMemoryRange,
        step: usize,
        eip: u32,
        caller: Option<u32>,
        detail: String,
    ) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let mut state = BTreeMap::new();
        state.insert("memory_start".to_string(), hex32(range.start));
        state.insert("memory_end".to_string(), hex32(range.end));
        if let Some(path) = &range.archive_path {
            state.insert("archive_path".to_string(), path.clone());
        }
        if let Some(size) = range.archive_size {
            state.insert("archive_size".to_string(), size.to_string());
        }
        if let Some(source_start) = range.source_start {
            state.insert("source_start".to_string(), hex32(source_start));
        }
        if let Some(source_end) = range.source_end {
            state.insert("source_end".to_string(), hex32(source_end));
        }
        self.trace_emit(RuntimeTraceEvent {
            event: event.to_string(),
            pc: Some(hex32(eip)),
            caller: caller.map(hex32),
            address: Some(hex32(range.start)),
            resource_name: Some(range.resource_name.clone()),
            resource_type: Some(range.resource_type.clone()),
            archive_offset: range.archive_offset.map(hex32),
            pixel_hash: range.pixel_hash.clone(),
            byte_length: Some(range.end.saturating_sub(range.start) as usize),
            detail: Some(detail),
            state,
            ..self.trace_event_base(step, eip)
        });
    }

    fn apply_surface_label_from_range(
        &mut self,
        surface_handle: u32,
        resource: &ResourceMemoryRange,
        step: usize,
        eip: u32,
        caller: u32,
        reason: &str,
    ) {
        let Some(surface) = self.runtime.surfaces.get(&surface_handle) else {
            return;
        };
        let pixel_hash = self.surface_pixel_hash(surface_handle);
        let palette_hash = self.surface_palette_hash(surface_handle);
        let label = SurfaceTraceLabel {
            resource_name: resource.resource_name.clone(),
            resource_type: resource.resource_type.clone(),
            resource_slot: None,
            archive_path: resource.archive_path.clone(),
            archive_offset: resource.archive_offset,
            archive_size: resource.archive_size,
            source_start: Some(resource.start),
            source_end: Some(resource.end),
            pixel_hash: pixel_hash.clone(),
            palette_hash: palette_hash.clone(),
        };
        let changed = self
            .runtime
            .surface_labels
            .get(&surface_handle)
            .is_none_or(|existing| {
                existing.resource_name != label.resource_name
                    || existing.resource_type != label.resource_type
                    || existing.pixel_hash != label.pixel_hash
            });
        self.runtime
            .surface_labels
            .insert(surface_handle, label.clone());
        if !changed || !self.runtime.tracer.enabled {
            return;
        }
        let mut state = self.surface_trace_state(surface_handle, true);
        if let Some(path) = &label.archive_path {
            state.insert("archive_path".to_string(), path.clone());
        }
        if let Some(size) = label.archive_size {
            state.insert("archive_size".to_string(), size.to_string());
        }
        if let Some(start) = label.source_start {
            state.insert("source_memory_start".to_string(), hex32(start));
        }
        if let Some(end) = label.source_end {
            state.insert("source_memory_end".to_string(), hex32(end));
        }
        state.insert("reason".to_string(), reason.to_string());
        self.trace_emit(RuntimeTraceEvent {
            event: "resource-surface-label".to_string(),
            pc: Some(hex32(eip)),
            caller: Some(hex32(caller)),
            surface_handle: Some(hex32(surface_handle)),
            source_label: Some(label.resource_name.clone()),
            source_resource_name: Some(label.resource_name.clone()),
            source_surface_size: self.surface_size_string(surface_handle),
            resource_name: Some(label.resource_name),
            resource_type: Some(label.resource_type),
            resource_slot: label.resource_slot,
            archive_offset: label.archive_offset.map(hex32),
            image_width: Some(surface.width),
            image_height: Some(surface.height),
            color_key: Some(Self::surface_color_key_label(surface.source_color_key)),
            pixel_hash,
            palette_hash,
            detail: Some(format!(
                "surface 0x{surface_handle:08X} labeled from resource via {reason}"
            )),
            state,
            ..self.trace_event_base(step, eip)
        });
    }

    fn append_surface_trace_state(
        &self,
        state: &mut BTreeMap<String, String>,
        prefix: &str,
        surface_handle: u32,
        include_hashes: bool,
    ) {
        let Some(surface) = self.runtime.surfaces.get(&surface_handle) else {
            return;
        };
        state.insert(format!("{prefix}_surface"), hex32(surface_handle));
        state.insert(
            format!("{prefix}_surface_size"),
            self.surface_size_label(surface),
        );
        state.insert(format!("{prefix}_memory_va"), hex32(surface.memory_va));
        state.insert(format!("{prefix}_pitch"), surface.pitch.to_string());
        state.insert(format!("{prefix}_bpp"), surface.bpp.to_string());
        state.insert(format!("{prefix}_caps"), hex32(surface.caps));
        state.insert(
            format!("{prefix}_color_key"),
            Self::surface_color_key_label(surface.source_color_key),
        );
        if let Some(label) = self.runtime.surface_labels.get(&surface_handle) {
            state.insert(format!("{prefix}_label"), label.resource_name.clone());
            state.insert(
                format!("{prefix}_resource_name"),
                label.resource_name.clone(),
            );
            state.insert(
                format!("{prefix}_resource_type"),
                label.resource_type.clone(),
            );
            if let Some(offset) = label.archive_offset {
                state.insert(format!("{prefix}_archive_offset"), hex32(offset));
            }
            if let Some(path) = &label.archive_path {
                state.insert(format!("{prefix}_archive_path"), path.clone());
            }
        }
        if include_hashes {
            if let Some(pixel_hash) = self.surface_pixel_hash(surface_handle) {
                state.insert(format!("{prefix}_pixel_hash"), pixel_hash);
            }
            if let Some(palette_hash) = self.surface_palette_hash(surface_handle) {
                state.insert(format!("{prefix}_palette_hash"), palette_hash);
            }
        }
    }

    fn surface_trace_state(
        &self,
        surface_handle: u32,
        include_hashes: bool,
    ) -> BTreeMap<String, String> {
        let mut state = BTreeMap::new();
        self.append_surface_trace_state(&mut state, "surface", surface_handle, include_hashes);
        state
    }

    fn surface_trace_label(&self, surface_handle: u32) -> Option<String> {
        if let Some(label) = self.runtime.surface_labels.get(&surface_handle) {
            return Some(label.resource_name.clone());
        }
        let surface = self.runtime.surfaces.get(&surface_handle)?;
        if surface.caps & DDSCAPS_PRIMARYSURFACE != 0 {
            return Some("primary-surface".to_string());
        }
        if surface.caps & DDSCAPS_BACKBUFFER != 0 {
            return Some("backbuffer".to_string());
        }
        Some(format!(
            "surface {} @{}",
            self.surface_size_label(surface),
            hex32(surface.memory_va)
        ))
    }

    fn surface_resource_name(&self, surface_handle: u32) -> Option<String> {
        self.runtime
            .surface_labels
            .get(&surface_handle)
            .map(|label| label.resource_name.clone())
    }

    fn surface_resource_type(&self, surface_handle: u32) -> Option<String> {
        self.runtime
            .surface_labels
            .get(&surface_handle)
            .map(|label| label.resource_type.clone())
    }

    fn surface_size_string(&self, surface_handle: u32) -> Option<String> {
        self.runtime
            .surfaces
            .get(&surface_handle)
            .map(|surface| self.surface_size_label(surface))
    }

    fn surface_size_label(&self, surface: &VirtualSurface) -> String {
        format!("{}x{}x{}", surface.width, surface.height, surface.bpp)
    }

    fn surface_color_key_label(key: Option<SurfaceColorKey>) -> String {
        key.map(|key| format!("{}..{}", key.low, key.high))
            .unwrap_or_else(|| "none".to_string())
    }

    fn surface_pixel_hash(&self, surface_handle: u32) -> Option<String> {
        let surface = self.runtime.surfaces.get(&surface_handle)?;
        let bytes = self
            .image
            .read_bytes_va(surface.memory_va, surface.pixel_len().ok()?)
            .ok()?;
        Some(hash_bytes_hex(&bytes))
    }

    fn surface_palette_hash(&self, surface_handle: u32) -> Option<String> {
        let surface = self.runtime.surfaces.get(&surface_handle)?;
        let palette_handle = surface.palette?;
        let palette = self.runtime.palettes.get(&palette_handle)?;
        Some(hash_palette_entries(&palette.entries))
    }

    fn resource_type_from_name(name: &str) -> String {
        let ext = name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "cns" => "CNS".to_string(),
            "wlk" => "WLK".to_string(),
            "mlk" => "MLK".to_string(),
            "fld" => "FLD".to_string(),
            "mid" => "MIDI".to_string(),
            "wav" => "WAV".to_string(),
            _ => "archive-resource".to_string(),
        }
    }

    fn remember_resource_memory_range(&mut self, range: ResourceMemoryRange) {
        if range.start >= range.end {
            return;
        }
        self.runtime.resource_memory_ranges.push_back(range);
        while self.runtime.resource_memory_ranges.len() > 2048 {
            self.runtime.resource_memory_ranges.pop_front();
        }
    }

    fn resource_range_at(&self, va: u32) -> Option<ResourceMemoryRange> {
        self.runtime
            .resource_memory_ranges
            .iter()
            .rev()
            .find(|range| va >= range.start && va < range.end)
            .cloned()
    }

    fn surface_for_memory(&self, memory_va: u32) -> Option<(u32, SurfaceRect)> {
        for (&object, surface) in &self.runtime.surfaces {
            if !surface.contains_memory_va(memory_va) {
                continue;
            }
            let rect = surface
                .memory_write_rect(memory_va)
                .unwrap_or_else(|| surface.bounds());
            return Some((object, rect));
        }
        None
    }

    fn label_surface_for_memory_upload(
        &mut self,
        dest: u32,
        resource: Option<&ResourceMemoryRange>,
        step: usize,
        eip: u32,
        caller: u32,
        reason: &str,
    ) {
        let Some((surface_handle, rect)) = self.surface_for_memory(dest) else {
            return;
        };
        if let Some(resource) = resource {
            self.apply_surface_label_from_range(
                surface_handle,
                resource,
                step,
                eip,
                caller,
                reason,
            );
        }
        self.trace_surface_upload(surface_handle, rect, step, eip, caller, reason, resource);
    }

    fn is_audio_api_call(call: &ApiCallEvent) -> bool {
        call.dll == "WINMM"
            || call.dll == "DSOUND"
            || call.dll == "DSOUND-COM"
            || call.name.contains("DirectSound")
            || call.name.contains("SoundBuffer")
            || call.name.starts_with("midi")
            || call.detail.contains("MIDI")
            || call.detail.contains("sound buffer")
    }

    fn should_log_fast_sprite_blt(&mut self) -> bool {
        if !self.options.record_api_calls {
            return false;
        }
        let frame = self.runtime.frame_counter;
        if self.runtime.fast_sprite_blt_log_frame != frame {
            self.runtime.fast_sprite_blt_log_frame = frame;
            self.runtime.fast_sprite_blt_log_count = 0;
        }
        if self.runtime.fast_sprite_blt_log_count >= FAST_SPRITE_BLT_API_LOG_LIMIT {
            return false;
        }
        self.runtime.fast_sprite_blt_log_count += 1;
        true
    }

    fn fast_sprite_blt_context(
        &self,
        src_wrapper: u32,
        dst_wrapper: u32,
    ) -> Result<Option<FastSpriteBltContext>> {
        if src_wrapper == 0 || dst_wrapper == 0 {
            return Ok(None);
        }

        let current_object = self.image.read_u32_va(0x0055_A800).unwrap_or(0);
        if current_object == 0 {
            return Ok(None);
        }
        let object_flags = self.image.read_u32_va(current_object + 0x2c).unwrap_or(0);
        if object_flags & 0x208 != 0 {
            return Ok(None);
        }
        if self.image.read_u8_va(0x0046_76D4).unwrap_or(0) & 0x80 == 0 {
            return Ok(None);
        }

        let src_surface = self.image.read_u32_va(src_wrapper)?;
        let dst_surface = self.image.read_u32_va(dst_wrapper)?;
        if !self.runtime.surfaces.contains_key(&src_surface)
            || !self.runtime.surfaces.contains_key(&dst_surface)
        {
            return Ok(None);
        }

        let sprite_width = self.image.read_u16_va(src_wrapper + 0x2e)? as i16 as i32;
        let sprite_height = self.image.read_u16_va(src_wrapper + 0x30)? as i16 as i32;
        let columns = self.image.read_u16_va(src_wrapper + 0x32)? as i16 as i32;
        if sprite_width <= 0 || sprite_height <= 0 || columns <= 0 {
            return Ok(None);
        }

        let clip_rect = Self::read_signed_rect(
            &self.image,
            0x0055_AB08u32.saturating_add((object_flags & 0x7).saturating_mul(16)),
        )?;
        let flags = self
            .image
            .read_u32_va(0x0046_76F4)
            .unwrap_or(DDBLTFAST_SRCCOLORKEY);

        Ok(Some(FastSpriteBltContext {
            src_surface,
            dst_surface,
            sprite_width,
            sprite_height,
            columns,
            clip_rect,
            flags,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_fast_sprite_frame_with_context(
        &mut self,
        ctx: FastSpriteBltContext,
        step: usize,
        eip: u32,
        caller_va: u32,
        frame_index: u32,
        dst_left: i32,
        dst_top: i32,
        dst_rect_va: Option<u32>,
    ) -> Result<FastSpriteBltInfo> {
        let frame = (frame_index & 0xffff) as i32;
        let src_left = (frame % ctx.columns).saturating_mul(ctx.sprite_width);
        let src_top = (frame / ctx.columns).saturating_mul(ctx.sprite_height);
        let mut src_rect = SignedRect {
            left: src_left,
            top: src_top,
            right: src_left.saturating_add(ctx.sprite_width),
            bottom: src_top.saturating_add(ctx.sprite_height),
        };
        let mut dst_rect = SignedRect {
            left: dst_left,
            top: dst_top,
            right: dst_left.saturating_add(ctx.sprite_width),
            bottom: dst_top.saturating_add(ctx.sprite_height),
        };

        let visible = Self::clip_bltfast_rects(&mut dst_rect, &mut src_rect, ctx.clip_rect);
        if let Some(rect_va) = dst_rect_va {
            Self::write_signed_rect(&mut self.image, rect_va, dst_rect)?;
        }

        if visible {
            let src_rect_u32 = src_rect.to_surface_rect();
            let dst_rect_u32 = dst_rect.to_surface_rect();
            self.copy_surface_rect_inner_resolved(
                ctx.dst_surface,
                dst_rect_u32,
                ctx.src_surface,
                src_rect_u32,
                ctx.flags,
                None,
            )?;
            if self.should_log_fast_sprite_blt() {
                let color_key_detail = self.fast_color_key_detail(ctx.src_surface, ctx.flags, None);
                self.record_api_call(ApiCallEvent {
                    frame_counter: self.runtime.frame_counter,
                    step,
                    eip,
                    dll: "DDRAW-COM".to_string(),
                    name: "IDirectDrawSurface::BltFast".to_string(),
                    args: vec![
                        ctx.dst_surface,
                        dst_rect_u32.left,
                        dst_rect_u32.top,
                        ctx.src_surface,
                        0,
                        ctx.flags,
                    ],
                    result: 0,
                    stack_pop_bytes: 24,
                    detail: format!(
                        "bltfast caller=0x{caller_va:08X} fast surface 0x{:08X} srcRect={} -> 0x{:08X} at {},{} flags=0x{:08X} {}",
                        ctx.src_surface,
                        src_rect_u32.debug_label(),
                        ctx.dst_surface,
                        dst_rect_u32.left,
                        dst_rect_u32.top,
                        ctx.flags,
                        color_key_detail
                    ),
                });
            }
        }

        Ok(FastSpriteBltInfo {
            visible,
            src_surface: ctx.src_surface,
            dst_surface: ctx.dst_surface,
        })
    }

    fn read_signed_rect(image: &LoadedImage, va: u32) -> Result<SignedRect> {
        Ok(SignedRect {
            left: image.read_u32_va(va)? as i32,
            top: image.read_u32_va(va + 4)? as i32,
            right: image.read_u32_va(va + 8)? as i32,
            bottom: image.read_u32_va(va + 12)? as i32,
        })
    }

    fn write_signed_rect(image: &mut LoadedImage, va: u32, rect: SignedRect) -> Result<()> {
        image.write_u32_va(va, rect.left as u32)?;
        image.write_u32_va(va + 4, rect.top as u32)?;
        image.write_u32_va(va + 8, rect.right as u32)?;
        image.write_u32_va(va + 12, rect.bottom as u32)?;
        Ok(())
    }

    fn fixed16_screen_coord(value: u32) -> i32 {
        let signed = value as i32;
        signed.wrapping_add(if signed < 0 { 0xffff } else { 0 }) >> 16
    }

    fn clip_bltfast_rects(dst: &mut SignedRect, src: &mut SignedRect, clip: SignedRect) -> bool {
        if dst.left < clip.left {
            if dst.right <= clip.left {
                dst.left = 0;
                dst.right = 0;
                return false;
            }
            src.left = src.left.saturating_add(clip.left.saturating_sub(dst.left));
            dst.left = clip.left;
        }

        if clip.right <= dst.right {
            if clip.right <= dst.left {
                dst.left = 0;
                dst.right = 0;
                return false;
            }
            src.right = src
                .right
                .saturating_add(clip.right.saturating_sub(dst.right));
            dst.right = clip.right;
        }

        if clip.top > dst.top {
            if clip.top >= dst.bottom {
                dst.top = 0;
                dst.bottom = 0;
                return false;
            }
            src.top = src.top.saturating_add(clip.top.saturating_sub(dst.top));
            dst.top = clip.top;
        }

        if clip.bottom <= dst.bottom {
            if dst.top >= clip.bottom {
                dst.top = 0;
                dst.bottom = 0;
                return false;
            }
            src.bottom = src
                .bottom
                .saturating_add(clip.bottom.saturating_sub(dst.bottom));
            dst.bottom = clip.bottom;
        }

        true
    }

    fn com_stub_dll(interface: &str) -> &'static str {
        if interface.starts_with("IDirectSound") {
            "DSOUND-COM"
        } else {
            "DDRAW-COM"
        }
    }

    fn stack_arg(&self, index: usize) -> Result<u32> {
        self.image
            .read_u32_va(self.cpu.esp + 4 + (index as u32) * 4)
    }

    #[inline(never)]
    fn midi_stream_eof(&self, stream_va: u32) -> Result<bool> {
        Ok(self.image.read_u32_va(stream_va)? & 0x01 != 0)
    }

    #[inline(never)]
    fn set_midi_stream_eof(&mut self, stream_va: u32) -> Result<()> {
        let flags = self.image.read_u32_va(stream_va)?;
        self.image.write_u32_va(stream_va, flags | 0x01)
    }

    #[inline(never)]
    fn midi_stream_remaining(&self, stream_va: u32) -> Result<u32> {
        self.image.read_u32_va(stream_va + 0x08)
    }

    #[inline(never)]
    fn consume_midi_stream_byte(&mut self, stream_va: u32) -> Result<u8> {
        let remaining = self.midi_stream_remaining(stream_va)?;
        if remaining == 0 {
            self.set_midi_stream_eof(stream_va)?;
            return Ok(0);
        }

        let current = self.image.read_u32_va(stream_va + 0x10)?;
        let byte = self.image.read_u8_va(current)?;
        self.image
            .write_u32_va(stream_va + 0x10, current.wrapping_add(1))?;
        self.image.write_u32_va(stream_va + 0x08, remaining - 1)?;
        Ok(byte)
    }

    #[inline(never)]
    fn consume_midi_payload(
        &mut self,
        stream_va: u32,
        event_va: u32,
        len: u32,
        write_empty_ptr: bool,
    ) -> Result<bool> {
        let remaining = self.midi_stream_remaining(stream_va)?;
        if len > remaining {
            self.set_midi_stream_eof(stream_va)?;
            return Ok(false);
        }

        if len != 0 || write_empty_ptr {
            let current = self.image.read_u32_va(stream_va + 0x10)?;
            self.image.write_u32_va(event_va + 0x0c, current)?;
            self.image
                .write_u32_va(stream_va + 0x10, current.wrapping_add(len))?;
            self.image.write_u32_va(stream_va + 0x08, remaining - len)?;
        }
        Ok(true)
    }

    #[inline(never)]
    fn mark_midi_stream_loop_point(&mut self) -> Result<()> {
        let tail = self.image.read_u32_va(MIDI_STREAM_BLOCK_TAIL_VA)?;
        self.image.write_u32_va(MIDI_STREAM_BLOCK_STOP_VA, tail)?;
        let previous_tick = self.image.read_u32_va(MIDI_STREAM_PREVIOUS_TICK_VA)?;
        self.image
            .write_u32_va(MIDI_STREAM_LOOP_TICK_VA, previous_tick)
    }

    #[inline(never)]
    fn finish_midi_event_parse(&mut self, stream_va: u32, event_va: u32) -> Result<bool> {
        let tick = self.image.read_u32_va(stream_va + 0x14)?;
        self.image.write_u32_va(event_va, tick)?;
        if !self.midi_stream_eof(stream_va)? {
            let Some(delta) = self.read_midi_vlq_value(stream_va)? else {
                return Ok(false);
            };
            let next_tick = self
                .image
                .read_u32_va(stream_va + 0x14)?
                .wrapping_add(delta);
            self.image.write_u32_va(stream_va + 0x14, next_tick)?;
        }
        Ok(true)
    }

    #[inline(never)]
    fn read_midi_vlq_value(&mut self, stream_va: u32) -> Result<Option<u32>> {
        if self.midi_stream_eof(stream_va)? {
            return Ok(None);
        }

        let mut value = 0u32;
        loop {
            let remaining = self.midi_stream_remaining(stream_va)?;
            if remaining == 0 {
                self.set_midi_stream_eof(stream_va)?;
                return Ok(None);
            }

            let byte = self.consume_midi_stream_byte(stream_va)?;
            value = (value << 7) | u32::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                return Ok(Some(value));
            }
        }
    }

    #[inline(never)]
    fn read_midi_vlq(&mut self, stream_va: u32, out_va: u32) -> Result<Option<u32>> {
        let result = self.read_midi_vlq_value(stream_va)?;
        if let Some(value) = result {
            self.image.write_u32_va(out_va, value)?;
        }
        Ok(result)
    }

    #[inline(never)]
    fn parse_midi_event(&mut self, stream_va: u32, event_va: u32) -> Result<bool> {
        self.image.write_u32_va(event_va + 0x0c, 0)?;
        if self.midi_stream_eof(stream_va)? || self.midi_stream_remaining(stream_va)? == 0 {
            return Ok(false);
        }

        let first = self.consume_midi_stream_byte(stream_va)?;
        if first & 0x80 == 0 {
            let running = self.image.read_u8_va(stream_va + 0x18)?;
            if running == 0 {
                return Ok(false);
            }
            self.image.write_u8_va(event_va + 4, running)?;
            self.image.write_u8_va(event_va + 5, first)?;
            self.image.write_u32_va(event_va + 8, 2)?;

            let event_kind = running & 0xf0;
            if event_kind != 0xc0 && event_kind != 0xd0 {
                if self.midi_stream_remaining(stream_va)? == 0 {
                    self.set_midi_stream_eof(stream_va)?;
                    return Ok(false);
                }
                let data2 = self.consume_midi_stream_byte(stream_va)?;
                self.image.write_u8_va(event_va + 6, data2)?;
                self.image.write_u32_va(event_va + 8, 3)?;
            }
            return self.finish_midi_event_parse(stream_va, event_va);
        }

        if first & 0xf0 != 0xf0 {
            self.image.write_u8_va(event_va + 4, first)?;
            self.image.write_u8_va(stream_va + 0x18, first)?;
            let event_kind = first & 0xf0;
            let data_len = if event_kind == 0xc0 || event_kind == 0xd0 {
                1
            } else {
                2
            };
            self.image.write_u32_va(event_va + 8, data_len + 1)?;
            if self.midi_stream_remaining(stream_va)? < data_len {
                self.set_midi_stream_eof(stream_va)?;
                return Ok(false);
            }
            let data1 = self.consume_midi_stream_byte(stream_va)?;
            self.image.write_u8_va(event_va + 5, data1)?;
            if data_len == 2 {
                let data2 = self.consume_midi_stream_byte(stream_va)?;
                self.image.write_u8_va(event_va + 6, data2)?;
                if event_kind == 0xb0 && data1 == 0x1f && data2 == 0x01 {
                    self.mark_midi_stream_loop_point()?;
                }
            }
            return self.finish_midi_event_parse(stream_va, event_va);
        }

        if first == 0xf0 || first == 0xf7 {
            self.image.write_u8_va(event_va + 4, first)?;
            let Some(len) = self.read_midi_vlq(stream_va, event_va + 8)? else {
                return Ok(false);
            };
            if !self.consume_midi_payload(stream_va, event_va, len, true)? {
                return Ok(false);
            }
            return self.finish_midi_event_parse(stream_va, event_va);
        }

        if first != 0xff {
            return Ok(false);
        }

        self.image.write_u8_va(event_va + 4, first)?;
        if self.midi_stream_remaining(stream_va)? == 0 {
            self.set_midi_stream_eof(stream_va)?;
            return Ok(false);
        }
        let meta_type = self.consume_midi_stream_byte(stream_va)?;
        self.image.write_u8_va(event_va + 5, meta_type)?;
        let Some(len) = self.read_midi_vlq(stream_va, event_va + 8)? else {
            return Ok(false);
        };

        if (meta_type == 0x59 || meta_type == 0x58) && (len & 0x3fff) == 2 && (len >> 0x0e) == 0 {
            self.mark_midi_stream_loop_point()?;
        }

        if len != 0 && !self.consume_midi_payload(stream_va, event_va, len, false)? {
            return Ok(false);
        }
        if meta_type == 0x2f {
            self.set_midi_stream_eof(stream_va)?;
        }
        self.finish_midi_event_parse(stream_va, event_va)
    }

    #[inline(never)]
    fn fast_midi_event_parser(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(esp_before)?;
        let stream_va = self.stack_arg(0)?;
        let event_va = self.stack_arg(1)?;
        let ok = self.parse_midi_event(stream_va, event_va)?;
        self.cpu.eax = u32::from(ok);
        self.cpu.esp = esp_before.wrapping_add(4);
        self.cpu.eip = return_va;

        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            format!(
                "fast MIDI event parser => {} stream=0x{stream_va:08X} event=0x{event_va:08X}",
                if ok { "success" } else { "eof" }
            ),
            registers_before,
            Some(StackEffect {
                action: "cdecl-ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    #[inline(never)]
    fn fast_midi_vlq_reader(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(esp_before)?;
        let stream_va = self.stack_arg(0)?;
        let out_va = self.stack_arg(1)?;
        let result = self.read_midi_vlq(stream_va, out_va)?;
        self.cpu.eax = u32::from(result.is_some());
        self.cpu.esp = esp_before.wrapping_add(4);
        self.cpu.eip = return_va;

        let detail = match result {
            Some(value) => format!(
                "fast MIDI VLQ reader => success value=0x{value:08X} stream=0x{stream_va:08X}"
            ),
            None => format!("fast MIDI VLQ reader => eof stream=0x{stream_va:08X}"),
        };

        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            detail,
            registers_before,
            Some(StackEffect {
                action: "cdecl-ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn fast_midi_event_sink(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(esp_before)?;
        let event_va = self.stack_arg(0)?;
        let (write_ok, stream_detail) = self
            .write_midi_stream_event_from_sink(event_va)
            .unwrap_or_else(|error| {
                (
                    false,
                    format!("midi stream block write failed at 0x{event_va:08X}: {error}"),
                )
            });
        let audio_detail = self
            .capture_midi_stream_event(event_va)
            .unwrap_or_else(|| format!("midi event decode skipped at 0x{event_va:08X}"));
        self.cpu.eax = if write_ok { 1 } else { 0 };
        self.cpu.esp = esp_before.wrapping_add(4);
        self.cpu.eip = return_va;

        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            format!(
                "fast virtual MIDI event sink => {}; {stream_detail}; {audio_detail}",
                if write_ok { "success" } else { "failure" }
            ),
            registers_before,
            Some(StackEffect {
                action: "cdecl-ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn fast_literal_copy_loop(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let remaining_addr = self.cpu.ebp.wrapping_sub(0x0c);
        let previous_addr = self.cpu.ebp.wrapping_sub(0x1c);
        let source_addr = self.cpu.ebp.wrapping_sub(0x04);
        let dest_arg_addr = self.cpu.ebp.wrapping_add(0x08);
        let count = self.image.read_u32_va(remaining_addr)?;
        let source = self.image.read_u32_va(source_addr)?;
        let dest = self.image.read_u32_va(dest_arg_addr)?;
        let source_resource = self.resource_range_at(source);

        if count != 0 {
            let bytes = self.image.read_bytes_va(source, count as usize)?;
            self.image.write_bytes_va(dest, &bytes)?;
        }
        self.image
            .write_u32_va(source_addr, source.wrapping_add(count))?;
        self.image
            .write_u32_va(dest_arg_addr, dest.wrapping_add(count))?;
        self.image.write_u32_va(remaining_addr, 0xffff_ffff)?;
        self.image.write_u32_va(previous_addr, 0)?;
        self.cpu.eip = 0x0042_7AAE;
        if count != 0 {
            self.label_surface_for_memory_upload(
                dest,
                source_resource.as_ref(),
                step,
                eip,
                eip,
                "fast-literal-copy-loop",
            );
        }

        Ok(StepResult::Continue(self.event(
            step,
            eip,
            0x28,
            format!(
                "fast literal byte-copy loop count={count} src=0x{source:08X} dst=0x{dest:08X}"
            ),
            registers_before,
            None,
        )?))
    }

    fn fast_indexed_surface_copy_loop(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let width_addr = self.cpu.ebp.wrapping_sub(0x90);
        let source_addr = self.cpu.ebp.wrapping_sub(0x8c);
        let y_addr = self.cpu.ebp.wrapping_sub(0x18);
        let x_addr = self.cpu.ebp.wrapping_sub(0x14);
        let pitch_addr = self.cpu.ebp.wrapping_sub(0x0c);
        let dest_addr = self.cpu.ebp.wrapping_sub(0x08);
        let palette_arg_addr = self.cpu.ebp.wrapping_add(0x10);

        let width = self.image.read_u32_va(width_addr)?;
        let mut source = self.image.read_u32_va(source_addr)?;
        let source_start = source;
        let y_start = self.image.read_u32_va(y_addr)? as i32;
        let pitch = self.image.read_u32_va(pitch_addr)?;
        let dest = self.image.read_u32_va(dest_addr)?;
        let palette_offset = (self.image.read_u32_va(palette_arg_addr)? & 0xff) as u8;
        let source_resource = self.resource_range_at(source_start);

        let rows = if y_start < 0 { 0 } else { y_start as u32 + 1 };
        if width != 0 && rows != 0 {
            for y in (0..=y_start as u32).rev() {
                let mut row = self.image.read_bytes_va(source, width as usize)?;
                if palette_offset != 0 {
                    for byte in &mut row {
                        *byte = byte.wrapping_add(palette_offset);
                    }
                }
                let dst = dest.saturating_add(y.saturating_mul(pitch));
                self.image.write_bytes_va(dst, &row)?;
                source = source.wrapping_add(width);
            }
        }

        self.image.write_u32_va(source_addr, source)?;
        self.image.write_u32_va(y_addr, 0xffff_ffff)?;
        self.image.write_u32_va(x_addr, width)?;
        self.cpu.eip = 0x0041_9502;
        if rows != 0 && width != 0 {
            self.label_surface_for_memory_upload(
                dest,
                source_resource.as_ref(),
                step,
                eip,
                eip,
                "fast-indexed-surface-copy",
            );
        }
        self.mark_surface_dirty_by_memory(dest);

        Ok(StepResult::Continue(self.event(
            step,
            eip,
            0x5c,
            format!(
                "fast indexed surface copy rows={rows} width={width} pitch={pitch} src_end=0x{source:08X} dst=0x{dest:08X} add=0x{palette_offset:02X}"
            ),
            registers_before,
            None,
        )?))
    }

    fn fast_indexed_surface_decode(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let width_addr = self.cpu.ebp.wrapping_sub(0x90);
        let source_addr = self.cpu.ebp.wrapping_sub(0x8c);
        let mode_addr = self.cpu.ebp.wrapping_sub(0x10);
        let y_addr = self.cpu.ebp.wrapping_sub(0x18);
        let x_addr = self.cpu.ebp.wrapping_sub(0x14);
        let pitch_addr = self.cpu.ebp.wrapping_sub(0x0c);
        let dest_addr = self.cpu.ebp.wrapping_sub(0x08);
        let base_dest_addr = self.cpu.ebp.wrapping_sub(0x64);
        let height_addr = self.cpu.ebp.wrapping_sub(0x04);
        let source_arg_addr = self.cpu.ebp.wrapping_add(0x0c);
        let palette_arg_addr = self.cpu.ebp.wrapping_add(0x10);

        let width = self.image.read_u32_va(width_addr)?;
        let height = self.image.read_u32_va(height_addr)?;
        let pitch = self.image.read_u32_va(pitch_addr)?;
        let mode = self.image.read_u32_va(mode_addr)?;
        let mut source = self
            .image
            .read_u32_va(source_arg_addr)?
            .wrapping_add(8)
            .wrapping_add(mode.saturating_mul(4))
            .wrapping_add(4);
        let source_start = source;
        let dest = self.image.read_u32_va(base_dest_addr)?;
        let palette_offset = (self.image.read_u32_va(palette_arg_addr)? & 0xff) as u8;
        let source_resource = self.resource_range_at(source_start);

        if width != 0 && height != 0 {
            if mode >= 16 {
                for y in (0..height).rev() {
                    let mut row = self.image.read_bytes_va(source, width as usize)?;
                    if palette_offset != 0 {
                        for byte in &mut row {
                            *byte = byte.wrapping_add(palette_offset);
                        }
                    }
                    let dst = dest.saturating_add(y.saturating_mul(pitch));
                    self.image.write_bytes_va(dst, &row)?;
                    source = source.wrapping_add(width);
                }
            } else {
                let packed_width = width.div_ceil(2);
                for y in (0..height).rev() {
                    let packed = self.image.read_bytes_va(source, packed_width as usize)?;
                    let mut row = Vec::with_capacity(width as usize);
                    for byte in packed {
                        row.push((byte >> 4).wrapping_add(palette_offset));
                        if row.len() < width as usize {
                            row.push((byte & 0x0f).wrapping_add(palette_offset));
                        }
                    }
                    let dst = dest.saturating_add(y.saturating_mul(pitch));
                    self.image.write_bytes_va(dst, &row)?;
                    source = source.wrapping_add(packed_width);
                }
            }
        }

        self.image.write_u32_va(source_addr, source)?;
        self.image.write_u32_va(dest_addr, dest)?;
        self.image.write_u32_va(y_addr, 0xffff_ffff)?;
        self.image.write_u32_va(x_addr, width)?;
        self.cpu.eip = 0x0041_9502;
        if width != 0 && height != 0 {
            self.label_surface_for_memory_upload(
                dest,
                source_resource.as_ref(),
                step,
                eip,
                eip,
                "fast-indexed-surface-decode",
            );
        }
        self.mark_surface_dirty_by_memory(dest);

        let source_kind = if mode >= 16 { "8bpp" } else { "4bpp" };
        Ok(StepResult::Continue(self.event(
            step,
            eip,
            0x30,
            format!(
                "fast indexed surface decode {source_kind} rows={height} width={width} pitch={pitch} src_end=0x{source:08X} dst=0x{dest:08X} add=0x{palette_offset:02X}"
            ),
            registers_before,
            None,
        )?))
    }

    fn fast_table_byte_ramp(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(self.cpu.esp)?;
        let start = self.image.read_u8_va(self.cpu.esp + 4)?;
        let count = self.image.read_u8_va(self.cpu.esp + 8)?;
        let end = start.wrapping_add(count);
        let base = self.image.read_u32_va(0x0046_76E8).unwrap_or(0);
        let mut updates = 0usize;
        if end >= start && base != 0 {
            for value in start..end {
                let index = value as u32;
                for channel in 0..3u32 {
                    let target = self
                        .image
                        .read_u8_va(Self::palette_target_byte_va(index, channel))
                        .unwrap_or(0);
                    let ptr = base
                        .saturating_add(index.saturating_mul(4))
                        .saturating_add(channel);
                    if self.ramp_byte_toward(ptr, target)? {
                        updates += 1;
                    }
                }
            }
            self.image.write_u32_va(0x0055_9D98, 1)?;
            self.sync_directdraw_palette_from_memory(start as u32, count as u32)?;
        }
        self.cpu.eax = 0;
        self.cpu.esp = self.cpu.esp.wrapping_add(4);
        self.cpu.eip = return_va;
        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            format!(
                "fast table byte ramp start=0x{start:02X} count=0x{count:02X} updates={updates}"
            ),
            registers_before,
            Some(StackEffect {
                action: "ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn fast_palette_ramp_to_rgb(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(self.cpu.esp)?;
        let start = self.image.read_u8_va(self.cpu.esp + 4)?;
        let count = self.image.read_u8_va(self.cpu.esp + 8)?;
        let target_ptr = self.image.read_u32_va(self.cpu.esp + 12)?;
        let end = start.wrapping_add(count);
        let base = self.image.read_u32_va(0x0046_76E8).unwrap_or(0);
        let mut updates = 0usize;
        if end >= start && base != 0 {
            let targets = [
                self.image.read_u8_va(target_ptr).unwrap_or(0),
                self.image
                    .read_u8_va(target_ptr.wrapping_add(1))
                    .unwrap_or(0),
                self.image
                    .read_u8_va(target_ptr.wrapping_add(2))
                    .unwrap_or(0),
            ];
            for value in start..end {
                let index = value as u32;
                for channel in 0..3u32 {
                    let ptr = Self::palette_entry_byte_va(base, index, channel);
                    if self.ramp_byte_toward(ptr, targets[channel as usize])? {
                        updates += 1;
                    }
                }
            }
            self.image.write_u32_va(0x0055_9D98, 1)?;
            self.sync_directdraw_palette_from_memory(start as u32, count as u32)?;
        }
        self.cpu.eax = 0;
        self.cpu.esp = self.cpu.esp.wrapping_add(4);
        self.cpu.eip = return_va;
        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            format!(
                "fast palette ramp to rgb start=0x{start:02X} count=0x{count:02X} target=0x{target_ptr:08X} updates={updates}"
            ),
            registers_before,
            Some(StackEffect {
                action: "ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn try_fast_simple_sprite_blt(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<Option<StepResult>> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(esp_before)?;
        let src_wrapper = self.image.read_u32_va(esp_before + 4)?;
        let frame_index = self.image.read_u32_va(esp_before + 8)? & 0xffff;
        let dst_rect_va = self.image.read_u32_va(esp_before + 12)?;
        let dst_wrapper = self.image.read_u32_va(esp_before + 16)?;
        if dst_rect_va == 0 {
            return Ok(None);
        }

        let Some(ctx) = self.fast_sprite_blt_context(src_wrapper, dst_wrapper)? else {
            return Ok(None);
        };
        let dst_left = self.image.read_u32_va(dst_rect_va)? as i32;
        let dst_top = self.image.read_u32_va(dst_rect_va + 4)? as i32;
        let info = self.copy_fast_sprite_frame_with_context(
            ctx,
            step,
            eip,
            0x0041_9BC7,
            frame_index,
            dst_left,
            dst_top,
            Some(dst_rect_va),
        )?;
        let result = 0u32;

        self.cpu.eax = result;
        self.cpu.esp = esp_before.wrapping_add(4);
        self.cpu.eip = return_va;
        let stack = if self.options.record_events {
            Some(StackEffect {
                action: "cdecl-ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            })
        } else {
            None
        };
        Ok(Some(StepResult::Continue(self.event_lazy(
            step,
            eip,
            1,
            || {
                format!(
                    "fast simple sprite blt frame={frame_index} src=0x{:08X} dst=0x{:08X} visible={}",
                    info.src_surface, info.dst_surface, info.visible
                )
            },
            registers_before,
            stack,
        )?)))
    }

    fn try_fast_tile_group_blt(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<Option<StepResult>> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(esp_before)?;
        let src_wrapper = self.image.read_u32_va(esp_before + 4)?;
        let frame_index = self.image.read_u32_va(esp_before + 8)? & 0xffff;
        let dst_rect_va = self.image.read_u32_va(esp_before + 12)?;
        let dst_wrapper = self.image.read_u32_va(esp_before + 16)?;
        if src_wrapper == 0 || dst_wrapper == 0 || dst_rect_va == 0 {
            return Ok(None);
        }

        let Some(ctx) = self.fast_sprite_blt_context(src_wrapper, dst_wrapper)? else {
            return Ok(None);
        };
        let group_table = self.image.read_u32_va(src_wrapper + 0x34)?;
        if group_table == 0 {
            return Ok(None);
        }

        let entry = group_table.wrapping_add(frame_index.saturating_mul(8));
        let tile_cols = self.image.read_u16_va(entry)? as i16 as i32;
        let tile_rows = self.image.read_u16_va(entry + 2)? as i16 as i32;
        let tile_indices = self.image.read_u32_va(entry + 4)?;
        if tile_cols <= 0 || tile_rows <= 0 || tile_indices == 0 {
            return Ok(None);
        }
        let tile_count = tile_cols.saturating_mul(tile_rows);
        if tile_count <= 0 || tile_count > 8192 {
            return Ok(None);
        }

        let base_left = self.image.read_u32_va(dst_rect_va)? as i32;
        let base_top = self.image.read_u32_va(dst_rect_va + 4)? as i32;
        let mut non_empty_tiles = 0u32;
        let mut visible_tiles = 0u32;

        for row in 0..tile_rows {
            for col in 0..tile_cols {
                let index = row
                    .saturating_mul(tile_cols)
                    .saturating_add(col)
                    .saturating_mul(2) as u32;
                let tile_value = self.image.read_u16_va(tile_indices.wrapping_add(index))? as i16;
                if tile_value == -1 {
                    continue;
                }
                non_empty_tiles = non_empty_tiles.saturating_add(1);
                let dst_left = base_left.saturating_add(col.saturating_mul(ctx.sprite_width));
                let dst_top = base_top.saturating_add(row.saturating_mul(ctx.sprite_height));
                let info = self.copy_fast_sprite_frame_with_context(
                    ctx,
                    step,
                    eip,
                    0x0041_9BC7,
                    (tile_value as u32) & 0xffff,
                    dst_left,
                    dst_top,
                    None,
                )?;
                if info.visible {
                    visible_tiles = visible_tiles.saturating_add(1);
                }
            }
        }

        self.cpu.eax = 0;
        self.cpu.esp = esp_before.wrapping_add(4);
        self.cpu.eip = return_va;
        let stack = if self.options.record_events {
            Some(StackEffect {
                action: "cdecl-ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            })
        } else {
            None
        };
        Ok(Some(StepResult::Continue(self.event_lazy(
            step,
            eip,
            1,
            || {
                format!(
                    "fast tile group blt frame={frame_index} grid={}x{} non_empty={non_empty_tiles} visible={visible_tiles} src=0x{:08X} dst=0x{:08X}",
                    tile_cols, tile_rows, ctx.src_surface, ctx.dst_surface
                )
            },
            registers_before,
            stack,
        )?)))
    }

    fn try_fast_object_draw(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<Option<StepResult>> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(esp_before)?;
        let object = self.image.read_u32_va(esp_before + 4)?;
        if object == 0 {
            return Ok(None);
        }

        let object_frame = self.image.read_u32_va(object + 0x28)?;
        let source_index = (object_frame >> 16) & 0xff;
        let src_wrapper = self
            .image
            .read_u32_va(0x0055_ABD8u32.saturating_add(source_index.saturating_mul(4)))?;
        if src_wrapper == 0 {
            let saved_flags = self.image.read_u32_va(0x0046_76F4).unwrap_or(0);
            let saved_fx = self.image.read_u32_va(0x0046_76F8).unwrap_or(0);
            let object_flags = self.image.read_u32_va(object + 0x2c).unwrap_or(0);

            self.image.write_u32_va(0x0046_76CC, 0)?;
            self.image.write_u32_va(0x0055_A800, object)?;
            if object_flags & 0x80 != 0 {
                let mask = !self.image.read_u32_va(0x0046_76E0).unwrap_or(0);
                self.image.write_u32_va(0x0046_76F4, saved_flags & mask)?;
                self.image.write_u32_va(0x0046_76F8, 0x0100_0000)?;
            }
            self.image.write_u32_va(0x0046_76F4, saved_flags)?;
            self.image.write_u32_va(0x0046_76F8, saved_fx)?;

            self.cpu.eax = 0;
            self.cpu.esp = esp_before.wrapping_add(4);
            self.cpu.eip = return_va;
            let stack = if self.options.record_events {
                Some(StackEffect {
                    action: "cdecl-ret".to_string(),
                    value: return_va,
                    esp_before,
                    esp_after: self.cpu.esp,
                })
            } else {
                None
            };
            return Ok(Some(StepResult::Continue(self.event_lazy(
                step,
                eip,
                1,
                || {
                    format!(
                        "fast object draw skipped missing source wrapper object=0x{object:08X} sourceIndex={source_index}"
                    )
                },
                registers_before,
                stack,
            )?)));
        }
        let draw_proc = self.image.read_u32_va(src_wrapper + 0x1e).unwrap_or(0);
        if draw_proc != 0x0041_99A0 {
            return Ok(None);
        }

        let dst_index = self.image.read_u16_va(0x0046_76D0)? as i16 as i32;
        if dst_index < 0 {
            return Ok(None);
        }
        let dst_wrapper = self
            .image
            .read_u32_va(0x0055_ABD8u32.saturating_add((dst_index as u32).saturating_mul(4)))?;
        if dst_wrapper == 0 {
            return Ok(None);
        }

        let dst_left = Self::fixed16_screen_coord(self.image.read_u32_va(object + 0x1c)?);
        let dst_top = Self::fixed16_screen_coord(self.image.read_u32_va(object + 0x20)?);
        let saved_flags = self.image.read_u32_va(0x0046_76F4).unwrap_or(0);
        let saved_fx = self.image.read_u32_va(0x0046_76F8).unwrap_or(0);
        let object_flags = self.image.read_u32_va(object + 0x2c).unwrap_or(0);

        self.image.write_u32_va(0x0046_76CC, 0)?;
        self.image.write_u32_va(0x0055_A800, object)?;
        if object_flags & 0x80 != 0 {
            let mask = !self.image.read_u32_va(0x0046_76E0).unwrap_or(0);
            self.image.write_u32_va(0x0046_76F4, saved_flags & mask)?;
            self.image.write_u32_va(0x0046_76F8, 0x0100_0000)?;
        }

        let draw_result = match self.fast_sprite_blt_context(src_wrapper, dst_wrapper)? {
            Some(ctx) => self
                .copy_fast_sprite_frame_with_context(
                    ctx,
                    step,
                    eip,
                    0x0041_9BC7,
                    object_frame & 0xffff,
                    dst_left,
                    dst_top,
                    None,
                )
                .map(Some),
            None => Ok(None),
        };

        self.image.write_u32_va(0x0046_76F4, saved_flags)?;
        self.image.write_u32_va(0x0046_76F8, saved_fx)?;
        let Some(info) = draw_result? else {
            return Ok(None);
        };

        self.cpu.eax = 0;
        self.cpu.esp = esp_before.wrapping_add(4);
        self.cpu.eip = return_va;
        let stack = if self.options.record_events {
            Some(StackEffect {
                action: "cdecl-ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            })
        } else {
            None
        };
        Ok(Some(StepResult::Continue(self.event_lazy(
            step,
            eip,
            1,
            || {
                format!(
                    "fast object draw simple object=0x{object:08X} frame={} src=0x{:08X} dst=0x{:08X} at {dst_left},{dst_top} visible={}",
                    object_frame & 0xffff,
                    info.src_surface,
                    info.dst_surface,
                    info.visible
                )
            },
            registers_before,
            stack,
        )?)))
    }

    fn fast_palette_capture_target(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(self.cpu.esp)?;
        let start = self.image.read_u8_va(self.cpu.esp + 4)?;
        let count = self.image.read_u8_va(self.cpu.esp + 8)?;
        let base = self.image.read_u32_va(0x0046_76E8).unwrap_or(0);
        let mut copied = 0usize;
        if base != 0 {
            for offset in 0..count {
                let index = start.wrapping_add(offset) as u32;
                for channel in 0..3u32 {
                    let value = self
                        .image
                        .read_u8_va(Self::palette_entry_byte_va(base, index, channel))?;
                    self.image
                        .write_u8_va(Self::palette_target_byte_va(index, channel), value)?;
                }
                copied += 1;
            }
        }
        self.cpu.eax = 0;
        self.cpu.esp = self.cpu.esp.wrapping_add(4);
        self.cpu.eip = return_va;
        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            format!("fast palette target capture start=0x{start:02X} count=0x{count:02X} copied={copied}"),
            registers_before,
            Some(StackEffect {
                action: "ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn fast_palette_restore_target(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(self.cpu.esp)?;
        let start = self.image.read_u8_va(self.cpu.esp + 4)?;
        let count = self.image.read_u8_va(self.cpu.esp + 8)?;
        let base = self.image.read_u32_va(0x0046_76E8).unwrap_or(0);
        let mut copied = 0usize;
        if base != 0 {
            for offset in 0..count {
                let index = start.wrapping_add(offset) as u32;
                for channel in 0..3u32 {
                    let value = self
                        .image
                        .read_u8_va(Self::palette_target_byte_va(index, channel))?;
                    self.image
                        .write_u8_va(Self::palette_entry_byte_va(base, index, channel), value)?;
                }
                copied += 1;
            }
            self.image.write_u32_va(0x0055_9D98, 1)?;
            self.sync_directdraw_palette_from_memory(start as u32, count as u32)?;
        }
        self.cpu.eax = 0;
        self.cpu.esp = self.cpu.esp.wrapping_add(4);
        self.cpu.eip = return_va;
        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            format!("fast palette target restore start=0x{start:02X} count=0x{count:02X} copied={copied}"),
            registers_before,
            Some(StackEffect {
                action: "ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn fast_palette_copy_range(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(self.cpu.esp)?;
        let dest_start = self.image.read_u8_va(self.cpu.esp + 4)?;
        let source_start = self.image.read_u8_va(self.cpu.esp + 8)?;
        let count = self.image.read_u8_va(self.cpu.esp + 12)?;
        let base = self.image.read_u32_va(0x0046_76E8).unwrap_or(0);
        let mut copied = 0usize;
        if base != 0 {
            for offset in 0..count {
                let dest_index = dest_start.wrapping_add(offset) as u32;
                let source_index = source_start.wrapping_add(offset) as u32;
                for channel in 0..3u32 {
                    let value = self.image.read_u8_va(Self::palette_entry_byte_va(
                        base,
                        source_index,
                        channel,
                    ))?;
                    self.image.write_u8_va(
                        Self::palette_entry_byte_va(base, dest_index, channel),
                        value,
                    )?;
                }
                copied += 1;
            }
            self.image.write_u32_va(0x0055_9D98, 1)?;
            self.sync_directdraw_palette_from_memory(dest_start as u32, count as u32)?;
        }
        self.cpu.eax = 0;
        self.cpu.esp = self.cpu.esp.wrapping_add(4);
        self.cpu.eip = return_va;
        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            format!(
                "fast palette range copy dest=0x{dest_start:02X} source=0x{source_start:02X} count=0x{count:02X} copied={copied}"
            ),
            registers_before,
            Some(StackEffect {
                action: "ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn ramp_byte_toward(&mut self, ptr: u32, target: u8) -> Result<bool> {
        let current = self.image.read_u8_va(ptr).unwrap_or(target);
        if let Some(next) = Self::ramp_next_byte(current, target) {
            self.image.write_u8_va(ptr, next)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn palette_target_byte_va(index: u32, channel: u32) -> u32 {
        0x0055_9DA1u32
            .saturating_add(index.saturating_mul(4))
            .saturating_add(channel)
    }

    fn palette_entry_byte_va(base: u32, index: u32, channel: u32) -> u32 {
        base.saturating_add(index.saturating_mul(4))
            .saturating_add(channel)
    }

    fn sync_directdraw_palette_from_memory(&mut self, start: u32, count: u32) -> Result<usize> {
        let palette_object = self.image.read_u32_va(0x0046_76C4).unwrap_or(0);
        let base = self.image.read_u32_va(0x0046_76E8).unwrap_or(0);
        if palette_object == 0 || base == 0 || count == 0 {
            return Ok(0);
        }
        let start = start.min(255);
        let count = count.min(256 - start);
        self.load_palette_entries(
            palette_object,
            start,
            count,
            Self::palette_entry_byte_va(base, start, 0),
        )?;
        Ok(count as usize)
    }

    fn ramp_next_byte(current: u8, target: u8) -> Option<u8> {
        if current < target {
            Some(current.wrapping_add(1))
        } else if current > target {
            Some(current.wrapping_sub(1))
        } else {
            None
        }
    }

    fn fast_tile_flag_sweep(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(self.cpu.esp)?;
        let view_x = self.image.read_u16_va(0x0045_76DC)? as u32;
        let view_y = self.image.read_u16_va(0x0045_76DE)? as u32;
        let map_width = self.image.read_u16_va(0x0059_5ADA)? as u32;
        let prev_x = self.image.read_u16_va(0x0059_5ADE)? as u32;
        let prev_y = self.image.read_u16_va(0x0059_5AE0)? as u32;
        let mut cleared = 0usize;
        let mut animated = 0usize;
        let mut moved = 0usize;

        for y in 0..0x15u32 {
            for x in 0..0x25u32 {
                let flag_va = Self::visible_tile_flag_va(y, x);
                let original = self.image.read_u8_va(flag_va)?;
                let mut flags = original & 0xF9;
                if flags != original {
                    cleared += 1;
                }

                let map_index = view_y
                    .saturating_add(y)
                    .saturating_mul(map_width)
                    .saturating_add(view_x)
                    .saturating_add(x);
                let tile_flags = self.image.read_u16_va(Self::map_tile_flags_va(map_index))?;
                if tile_flags & 0x40 != 0 {
                    flags |= 0x01;
                    animated += 1;
                }
                self.image.write_u8_va(flag_va, flags)?;
            }
        }

        if view_y != prev_y || view_x != prev_x {
            for y in 0..0x15u32 {
                for x in 0..0x25u32 {
                    let current_index = view_y
                        .saturating_add(y)
                        .saturating_mul(map_width)
                        .saturating_add(view_x)
                        .saturating_add(x);
                    let previous_index = prev_y
                        .saturating_add(y)
                        .saturating_mul(map_width)
                        .saturating_add(prev_x)
                        .saturating_add(x);
                    let current = self
                        .image
                        .read_u16_va(Self::map_tile_id_va(current_index))?;
                    let previous = self
                        .image
                        .read_u16_va(Self::map_tile_id_va(previous_index))?;
                    if current != previous {
                        let flag_va = Self::visible_tile_flag_va(y, x);
                        let flags = self.image.read_u8_va(flag_va)? | 0x01;
                        self.image.write_u8_va(flag_va, flags)?;
                        moved += 1;
                    }
                }
            }
        }

        self.cpu.eax = 0;
        self.cpu.esp = self.cpu.esp.wrapping_add(4);
        self.cpu.eip = return_va;
        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            format!("fast tile flag sweep cleared={cleared} animated={animated} moved={moved}"),
            registers_before,
            Some(StackEffect {
                action: "ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn visible_tile_flag_va(y: u32, x: u32) -> u32 {
        0x0059_57D0 + y.saturating_mul(37).saturating_add(x)
    }

    fn map_tile_flags_va(index: u32) -> u32 {
        0x0058_D7D0 + index.saturating_mul(2)
    }

    fn map_tile_id_va(index: u32) -> u32 {
        0x0059_5AF0 + index.saturating_mul(2)
    }

    fn debug_bytes_to_string(bytes: &[u8]) -> String {
        if bytes
            .iter()
            .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
        {
            String::from_utf8_lossy(bytes).to_string()
        } else {
            bytes
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(" ")
        }
    }

    fn fast_table_string_lookup(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(self.cpu.esp)?;
        let target_ptr = self.image.read_u32_va(self.cpu.esp + 4)?;
        let out_index_ptr = self.image.read_u32_va(self.cpu.esp + 8)?;
        let table_id = self.image.read_u8_va(self.cpu.esp + 12)? as u32;
        let target = self.read_c_bytes(target_ptr, 1024)?;
        let entry = table_id.saturating_mul(12);
        let table_ptr = self.image.read_u32_va(0x0055_B2C4 + entry).unwrap_or(0);
        let mut found = false;
        let mut found_index = 0u32;
        let mut probe = Vec::new();

        if table_ptr != 0 {
            let count = self.image.read_u16_va(0x0055_B2C8 + entry).unwrap_or(0) as u32;
            let mut low = 0u32;
            let mut high = count.saturating_sub(1);

            loop {
                let mid = low.saturating_add(high) >> 1;
                probe = self.read_fixed_record_string(table_ptr + mid.saturating_mul(20), 12)?;
                match probe.cmp(&target) {
                    std::cmp::Ordering::Equal => {
                        found = true;
                        found_index = mid;
                        break;
                    }
                    std::cmp::Ordering::Less if high > low => {
                        low = mid.saturating_add(1);
                    }
                    std::cmp::Ordering::Greater if high > low => {
                        high = mid;
                    }
                    _ => break,
                }
                if high <= low {
                    let mid = low.saturating_add(high) >> 1;
                    probe =
                        self.read_fixed_record_string(table_ptr + mid.saturating_mul(20), 12)?;
                    if probe == target {
                        found = true;
                        found_index = mid;
                    }
                    break;
                }
            }
        }

        self.write_fixed_lookup_probe(&probe)?;
        if found && out_index_ptr != 0 {
            self.image
                .write_bytes_va(out_index_ptr, &(found_index as u16).to_le_bytes())?;
        }
        self.runtime.last_lookup_table = table_id;
        self.runtime.last_lookup_found = found;
        self.runtime.last_lookup_target = Self::debug_bytes_to_string(&target);
        self.runtime.last_lookup_probe = Self::debug_bytes_to_string(&probe);

        self.cpu.eax = if found { 1 } else { 0 };
        self.cpu.esp = self.cpu.esp.wrapping_add(4);
        self.cpu.eip = return_va;
        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            format!(
                "fast table string lookup table={} found={} index={}",
                table_id, found, found_index
            ),
            registers_before,
            Some(StackEffect {
                action: "ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn fast_archive_open(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(self.cpu.esp)?;
        let target_ptr = self.image.read_u32_va(self.cpu.esp + 4)?;
        let out_size_ptr = self.image.read_u32_va(self.cpu.esp + 8)?;
        let target = self.read_c_bytes(target_ptr, 1024)?;
        let target_name = Self::debug_bytes_to_string(&target);
        let mut detail = format!("missing archive resource {target_name}");
        let mut result = 0u32;

        if let Some((path, data, offset, size)) = self.find_fld_resource(&target)? {
            let handle = self.next_handle();
            let resource_start = offset as usize;
            let resource_end = resource_start.saturating_add(size as usize).min(data.len());
            let resource_hash = hash_bytes_hex(&data[resource_start..resource_end]);
            let resource_type = Self::resource_type_from_name(&target_name);
            self.runtime.files.insert(
                handle,
                VirtualFile::with_cursor(path.clone(), data, offset as usize, false),
            );
            let resource_info = ResourceTraceInfo {
                resource_name: target_name.clone(),
                resource_type,
                archive_path: path.clone(),
                archive_offset: offset,
                archive_size: size,
                resource_hash,
            };
            self.runtime
                .resource_handles
                .insert(handle, resource_info.clone());
            if self.runtime.tracer.enabled {
                let mut state = BTreeMap::new();
                state.insert("handle".to_string(), hex32(handle));
                state.insert("archive_path".to_string(), path.clone());
                state.insert("archive_size".to_string(), size.to_string());
                state.insert(
                    "resource_hash".to_string(),
                    resource_info.resource_hash.clone(),
                );
                self.trace_emit(RuntimeTraceEvent {
                    event: "resource-open".to_string(),
                    pc: Some(hex32(eip)),
                    caller: Some(hex32(return_va)),
                    result: Some(hex32(handle)),
                    resource_name: Some(resource_info.resource_name.clone()),
                    resource_type: Some(resource_info.resource_type.clone()),
                    archive_offset: Some(hex32(offset)),
                    pixel_hash: Some(resource_info.resource_hash.clone()),
                    byte_length: Some(size as usize),
                    detail: Some(format!(
                        "archive resource {} => {} offset=0x{offset:08X} size={size}",
                        resource_info.resource_name, path
                    )),
                    state,
                    ..self.trace_event_base(step, eip)
                });
            }
            if out_size_ptr != 0 {
                self.image.write_u32_va(out_size_ptr, size)?;
            }
            result = handle;
            detail = format!(
                "archive resource {target_name} => {path} offset=0x{offset:08X} size={size}"
            );
        }

        self.cpu.eax = result;
        self.cpu.esp = self.cpu.esp.wrapping_add(4);
        self.cpu.eip = return_va;
        Ok(StepResult::Continue(self.event(
            step,
            eip,
            1,
            format!("fast archive open: {detail}"),
            registers_before,
            Some(StackEffect {
                action: "ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn find_fld_resource(&self, target: &[u8]) -> Result<FldResourceLookup> {
        let (archive_path, data) =
            if let Some((name, data)) = self.image.memory_asset_bytes("GENSE.FLD") {
                (format!("memory:{name}"), data)
            } else {
                let archive_path = self.image.asset_root.join("GENSE.FLD");
                (normalize_path(&archive_path), fs::read(&archive_path)?)
            };
        if data.len() < 12 || &data[..8] != b"FLDF0100" {
            return Ok(None);
        }
        let count = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
        let target_lower = target
            .iter()
            .map(|byte| byte.to_ascii_lowercase())
            .collect::<Vec<_>>();
        for index in 0..count {
            let entry = 12 + index * 20;
            if entry + 20 > data.len() {
                break;
            }
            let name_end = data[entry..entry + 12]
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(12);
            let name = data[entry..entry + name_end]
                .iter()
                .map(|byte| byte.to_ascii_lowercase())
                .collect::<Vec<_>>();
            if name != target_lower {
                continue;
            }
            let offset = u32::from_le_bytes([
                data[entry + 12],
                data[entry + 13],
                data[entry + 14],
                data[entry + 15],
            ]);
            let size = u32::from_le_bytes([
                data[entry + 16],
                data[entry + 17],
                data[entry + 18],
                data[entry + 19],
            ]);
            let end = (offset as usize).saturating_add(size as usize);
            if end <= data.len() {
                return Ok(Some((archive_path, data, offset, size)));
            }
        }
        Ok(None)
    }

    fn read_fixed_record_string(&self, va: u32, max_len: usize) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        for offset in 0..max_len {
            let value = self.image.read_u8_va(va + offset as u32)?;
            if value == 0 {
                break;
            }
            bytes.push(value);
        }
        Ok(bytes)
    }

    fn write_fixed_lookup_probe(&mut self, value: &[u8]) -> Result<()> {
        let len = value.len().min(12);
        if len != 0 {
            self.image.write_bytes_va(0x0055_B2B0, &value[..len])?;
        }
        self.image.write_u8_va(0x0055_B2B0 + len as u32, 0)?;
        Ok(())
    }

    fn fast_resource_decompressor(
        &mut self,
        step: usize,
        eip: u32,
        registers_before: CpuState,
    ) -> Result<StepResult> {
        let esp_before = self.cpu.esp;
        let return_va = self.image.read_u32_va(self.cpu.esp)?;
        let mut dest = self.image.read_u32_va(self.cpu.esp + 4)?;
        let mut source = self.image.read_u32_va(self.cpu.esp + 8)?;
        let dest_start = dest;
        let source_start = source;
        let mut commands = 0usize;

        loop {
            commands += 1;
            if commands > 10_000_000 {
                return Err(PeError::Format(
                    "resource decompressor command limit exceeded".into(),
                ));
            }

            let control = self.image.read_u8_va(source)?;
            source = source.wrapping_add(1);
            if control == 0 {
                break;
            }

            match control & 0xf0 {
                0x00 => {
                    let count = ((control & 0x0f) as u32).wrapping_add(2);
                    let offset = self.image.read_u8_va(source)? as u32;
                    source = source.wrapping_add(1);
                    self.copy_resource_backref(&mut dest, offset, count)?;
                }
                0x10 => {
                    let count = ((control & 0x0f) as u32).wrapping_add(2);
                    let offset = self.image.read_u16_va(source)? as u32;
                    source = source.wrapping_add(2);
                    self.copy_resource_backref(&mut dest, offset, count)?;
                }
                0x20 => {
                    let mut count = ((control & 0x0f) as u32) << 8;
                    count = count.wrapping_add(self.image.read_u8_va(source)? as u32);
                    source = source.wrapping_add(1);
                    let offset = self.image.read_u8_va(source)? as u32;
                    source = source.wrapping_add(1);
                    self.copy_resource_backref(&mut dest, offset, count)?;
                }
                0x30 => {
                    let mut count = ((control & 0x0f) as u32) << 8;
                    count = count.wrapping_add(self.image.read_u8_va(source)? as u32);
                    source = source.wrapping_add(1);
                    let offset = self.image.read_u16_va(source)? as u32;
                    source = source.wrapping_add(2);
                    self.copy_resource_backref(&mut dest, offset, count)?;
                }
                0x40 | 0x50 => {
                    let count = (control & 0x1f) as usize;
                    if count != 0 {
                        let bytes = self.image.read_bytes_va(source, count)?;
                        self.image.write_bytes_va(dest, &bytes)?;
                    }
                    source = source.wrapping_add(count as u32);
                    dest = dest.wrapping_add(count as u32);
                }
                0x60 | 0x70 => {
                    let mut count = ((control & 0x1f) as u32) << 8;
                    count = count.wrapping_add(self.image.read_u8_va(source)? as u32);
                    source = source.wrapping_add(1);
                    if count != 0 {
                        let bytes = self.image.read_bytes_va(source, count as usize)?;
                        self.image.write_bytes_va(dest, &bytes)?;
                    }
                    source = source.wrapping_add(count);
                    dest = dest.wrapping_add(count);
                }
                _ => {
                    let literal_count = ((control & 0x70) >> 4) as usize;
                    if literal_count != 0 {
                        let bytes = self.image.read_bytes_va(source, literal_count)?;
                        self.image.write_bytes_va(dest, &bytes)?;
                    }
                    source = source.wrapping_add(literal_count as u32);
                    dest = dest.wrapping_add(literal_count as u32);

                    let offset = self.image.read_u8_va(source)? as u32;
                    source = source.wrapping_add(1);
                    let count = ((control & 0x0f) as u32).wrapping_add(2);
                    self.copy_resource_backref(&mut dest, offset, count)?;
                }
            }
        }

        self.image.write_u32_va(0x0058_D7C4, dest)?;
        self.image.write_u32_va(0x0058_D7C8, source)?;
        self.cpu.eax = source;
        self.cpu.eip = return_va;
        self.cpu.esp = self.cpu.esp.wrapping_add(4);
        let source_resource = self.resource_range_at(source_start);
        let decoded_resource = source_resource.as_ref().and_then(|resource| {
            let decoded_len = dest.saturating_sub(dest_start) as usize;
            let decoded_bytes = self.image.read_bytes_va(dest_start, decoded_len).ok()?;
            Some(ResourceMemoryRange {
                start: dest_start,
                end: dest,
                resource_name: resource.resource_name.clone(),
                resource_type: resource.resource_type.clone(),
                archive_path: resource.archive_path.clone(),
                archive_offset: resource.archive_offset,
                archive_size: resource.archive_size,
                source_start: Some(source_start),
                source_end: Some(source),
                pixel_hash: Some(hash_bytes_hex(&decoded_bytes)),
            })
        });
        if let Some(range) = decoded_resource.clone() {
            self.remember_resource_memory_range(range.clone());
            self.trace_resource_memory_event(
                "resource-decode",
                &range,
                step,
                eip,
                Some(return_va),
                format!(
                    "decoded {} into 0x{dest_start:08X}->0x{dest:08X}",
                    range.resource_name
                ),
            );
            self.label_surface_for_memory_upload(
                dest_start,
                Some(&range),
                step,
                eip,
                return_va,
                "fast-resource-decompressor",
            );
        }
        self.mark_surface_dirty_by_memory(dest_start);

        Ok(StepResult::Continue(self.event(
            step,
            eip,
            0xb8,
            format!(
                "fast resource decompressor commands={commands} src=0x{source_start:08X}->0x{source:08X} dst=0x{dest_start:08X}->0x{dest:08X}"
            ),
            registers_before,
            Some(StackEffect {
                action: "ret".to_string(),
                value: return_va,
                esp_before,
                esp_after: self.cpu.esp,
            }),
        )?))
    }

    fn copy_resource_backref(&mut self, dest: &mut u32, offset: u32, count: u32) -> Result<()> {
        let mut source = dest.wrapping_sub(offset);
        for _ in 0..count {
            let value = self.image.read_u8_va(source)?;
            self.image.write_u8_va(*dest, value)?;
            source = source.wrapping_add(1);
            *dest = dest.wrapping_add(1);
        }
        Ok(())
    }

    fn next_handle(&mut self) -> u32 {
        let handle = self.runtime.next_handle;
        self.runtime.next_handle = self.runtime.next_handle.wrapping_add(4);
        handle
    }

    fn alloc_heap(&mut self, size: usize, align: u32) -> Result<u32> {
        let size = size.max(1);
        let align = align.max(1);
        let mask = align - 1;

        for index in 0..self.runtime.heap_free_blocks.len() {
            let (block_ptr, block_size) = self.runtime.heap_free_blocks[index];
            let aligned_ptr = (block_ptr + mask) & !mask;
            let prefix = aligned_ptr.saturating_sub(block_ptr) as usize;
            if block_size < prefix || block_size - prefix < size {
                continue;
            }

            self.runtime.heap_free_blocks.remove(index);
            if prefix > 0 {
                self.runtime.heap_free_blocks.push((block_ptr, prefix));
            }
            let suffix = block_size - prefix - size;
            if suffix > 0 {
                self.runtime
                    .heap_free_blocks
                    .push((aligned_ptr + size as u32, suffix));
            }
            self.runtime.heap_allocations.insert(aligned_ptr, size);
            self.write_zeroes(aligned_ptr, size)?;
            return Ok(aligned_ptr);
        }

        let ptr = self.alloc_scratch(size, align)?;
        self.runtime.heap_allocations.insert(ptr, size);
        Ok(ptr)
    }

    fn free_heap(&mut self, ptr: u32) -> bool {
        if ptr == 0 {
            return true;
        }
        let Some(size) = self.runtime.heap_allocations.remove(&ptr) else {
            return false;
        };
        self.runtime.heap_free_blocks.push((ptr, size));
        self.coalesce_heap_free_blocks();
        true
    }

    fn coalesce_heap_free_blocks(&mut self) {
        self.runtime
            .heap_free_blocks
            .sort_by_key(|(ptr, _size)| *ptr);
        let mut merged: Vec<(u32, usize)> = Vec::new();
        for (ptr, size) in self.runtime.heap_free_blocks.drain(..) {
            if let Some((last_ptr, last_size)) = merged.last_mut() {
                let last_end = (*last_ptr).saturating_add(*last_size as u32);
                if last_end == ptr {
                    *last_size += size;
                    continue;
                }
            }
            merged.push((ptr, size));
        }
        self.runtime.heap_free_blocks = merged;
    }

    fn alloc_scratch(&mut self, size: usize, align: u32) -> Result<u32> {
        let align = align.max(1);
        let mask = align - 1;
        let ptr = (self.runtime.next_scratch + mask) & !mask;
        let end = ptr.saturating_add(size as u32);
        if end > self.image.scratch_base() + self.image.scratch_size() {
            return Err(PeError::Format("scratch memory exhausted".into()));
        }
        self.runtime.next_scratch = end;
        self.write_zeroes(ptr, size)?;
        Ok(ptr)
    }

    fn create_com_stub(
        &mut self,
        interface: &'static str,
        method: &'static str,
        arg_count: usize,
        action: ComAction,
    ) -> Result<u32> {
        let stub_va = self.alloc_heap(4, 4)?;
        self.runtime.com_stubs.insert(
            stub_va,
            ComStub {
                interface: interface.to_string(),
                method: method.to_string(),
                arg_count,
                action,
            },
        );
        Ok(stub_va)
    }

    fn register_com_stub_for_vtable(&mut self, vtable: u32, stub: u32) {
        if let Some((_object, com_object)) = self
            .runtime
            .com_objects
            .iter_mut()
            .find(|(_object, com_object)| com_object.vtable == vtable)
        {
            com_object.stubs.push(stub);
            com_object.allocations.push(stub);
        }
    }

    fn register_com_allocation(&mut self, object: u32, ptr: u32) {
        if ptr == 0 || !self.runtime.heap_allocations.contains_key(&ptr) {
            return;
        }
        if let Some(com_object) = self.runtime.com_objects.get_mut(&object)
            && !com_object.allocations.contains(&ptr)
        {
            com_object.allocations.push(ptr);
        }
    }

    fn add_ref_com_object(&mut self, object: u32) -> u32 {
        let Some(com_object) = self.runtime.com_objects.get_mut(&object) else {
            return 1;
        };
        com_object.ref_count = com_object.ref_count.saturating_add(1).max(1);
        com_object.ref_count
    }

    fn release_com_object(&mut self, object: u32) -> u32 {
        let Some(com_object) = self.runtime.com_objects.get_mut(&object) else {
            return 0;
        };
        if com_object.ref_count > 1 {
            com_object.ref_count -= 1;
            return com_object.ref_count;
        }

        let Some(com_object) = self.runtime.com_objects.remove(&object) else {
            return 0;
        };
        self.cleanup_released_com_object(object, &com_object);
        0
    }

    fn cleanup_released_com_object(&mut self, object: u32, com_object: &VirtualComObject) {
        match com_object.kind {
            ComObjectKind::DirectSoundBuffer => {
                self.stop_sound_buffer(object);
                self.runtime.sound_buffers.remove(&object);
                self.runtime.audio_events.push(AudioEvent::PcmDispose {
                    frame_counter: self.runtime.frame_counter,
                    object,
                });
                self.clear_sound_manager_slots_for_object(object);
            }
            ComObjectKind::DirectDrawSurface => self.release_surface_state(object),
            ComObjectKind::DirectDrawPalette => {
                self.runtime.palettes.remove(&object);
                for surface in self.runtime.surfaces.values_mut() {
                    if surface.palette == Some(object) {
                        surface.palette = None;
                    }
                }
            }
            ComObjectKind::DirectDraw
            | ComObjectKind::DirectSound
            | ComObjectKind::DirectDrawClipper => {}
        }

        for stub in &com_object.stubs {
            self.runtime.com_stubs.remove(stub);
        }
        for ptr in &com_object.allocations {
            let _ = self.free_heap(*ptr);
        }
    }

    fn release_surface_state(&mut self, object: u32) {
        let released = self.runtime.surfaces.remove(&object);
        if released.is_none() {
            return;
        }
        for surface in self.runtime.surfaces.values_mut() {
            if surface.attached_surface == Some(object) {
                surface.attached_surface = None;
            }
        }
        self.runtime
            .dcs
            .retain(|_hdc, dc| dc.surface != Some(object));
        self.runtime
            .text_draws
            .retain(|draw| draw.surface != object);
        if self
            .runtime
            .last_left_status_text
            .as_ref()
            .is_some_and(|draw| draw.surface == object)
        {
            self.runtime.last_left_status_text = None;
        }
    }

    fn clear_sound_manager_slots_for_object(&mut self, object: u32) {
        for index in 0..SOUND_MANAGER_SLOT_COUNT {
            let slot = SOUND_MANAGER_SLOT_BASE + index * SOUND_MANAGER_SLOT_STRIDE;
            if self.image.read_u32_va(slot).ok().unwrap_or(0) != object {
                continue;
            }
            let _ = self.image.write_u32_va(slot, 0);
            let _ = self
                .image
                .write_bytes_va(slot + SOUND_MANAGER_SLOT_SOUND_ID, &0xFFFFu16.to_le_bytes());
            let _ = self
                .image
                .write_bytes_va(slot + SOUND_MANAGER_SLOT_VARIANT, &0xFFFFu16.to_le_bytes());
            let _ = self
                .image
                .write_bytes_va(slot + SOUND_MANAGER_SLOT_ACTIVE, &0u16.to_le_bytes());
        }
    }

    fn write_com_method(
        &mut self,
        vtable: u32,
        offset: u32,
        interface: &'static str,
        method: &'static str,
        arg_count: usize,
        action: ComAction,
    ) -> Result<()> {
        let stub = self.create_com_stub(interface, method, arg_count, action)?;
        self.image.write_u32_va(vtable + offset, stub)?;
        self.register_com_stub_for_vtable(vtable, stub);
        Ok(())
    }

    fn write_iunknown_methods(&mut self, vtable: u32, interface: &'static str) -> Result<()> {
        self.write_com_method(
            vtable,
            0x00,
            interface,
            "QueryInterface",
            3,
            ComAction::QueryInterface,
        )?;
        self.write_com_method(vtable, 0x04, interface, "AddRef", 1, ComAction::AddRef)?;
        self.write_com_method(vtable, 0x08, interface, "Release", 1, ComAction::Release)
    }

    fn create_com_object(&mut self, kind: ComObjectKind, vtable_size: usize) -> Result<(u32, u32)> {
        let vtable = self.alloc_heap(vtable_size, 4)?;
        let object = self.alloc_heap(4, 4)?;
        self.image.write_u32_va(object, vtable)?;
        self.runtime.com_objects.insert(
            object,
            VirtualComObject {
                kind,
                ref_count: 1,
                vtable,
                allocations: vec![vtable, object],
                stubs: Vec::new(),
            },
        );
        Ok((object, vtable))
    }

    fn create_direct_draw_object(&mut self) -> Result<u32> {
        let (object, vtable) = self.create_com_object(ComObjectKind::DirectDraw, 0x60)?;
        self.write_iunknown_methods(vtable, "IDirectDraw")?;
        self.write_com_method(
            vtable,
            0x10,
            "IDirectDraw",
            "CreateClipper",
            4,
            ComAction::DirectDrawCreateClipper,
        )?;
        self.write_com_method(
            vtable,
            0x14,
            "IDirectDraw",
            "CreatePalette",
            5,
            ComAction::DirectDrawCreatePalette,
        )?;
        self.write_com_method(
            vtable,
            0x18,
            "IDirectDraw",
            "CreateSurface",
            4,
            ComAction::DirectDrawCreateSurface,
        )?;
        self.write_com_method(
            vtable,
            0x50,
            "IDirectDraw",
            "SetCooperativeLevel",
            3,
            ComAction::DirectDrawSetCooperativeLevel,
        )?;
        self.write_com_method(
            vtable,
            0x54,
            "IDirectDraw",
            "SetDisplayMode",
            4,
            ComAction::DirectDrawSetDisplayMode,
        )?;
        Ok(object)
    }

    fn create_direct_sound_object(&mut self) -> Result<u32> {
        let (object, vtable) = self.create_com_object(ComObjectKind::DirectSound, 0x2c)?;
        self.write_iunknown_methods(vtable, "IDirectSound")?;
        self.write_com_method(
            vtable,
            0x0C,
            "IDirectSound",
            "CreateSoundBuffer",
            4,
            ComAction::DirectSoundCreateSoundBuffer,
        )?;
        self.write_com_method(vtable, 0x10, "IDirectSound", "GetCaps", 2, ComAction::Noop)?;
        self.write_com_method(
            vtable,
            0x14,
            "IDirectSound",
            "DuplicateSoundBuffer",
            3,
            ComAction::Noop,
        )?;
        self.write_com_method(
            vtable,
            0x18,
            "IDirectSound",
            "SetCooperativeLevel",
            3,
            ComAction::DirectSoundSetCooperativeLevel,
        )?;
        self.write_com_method(vtable, 0x1C, "IDirectSound", "Compact", 1, ComAction::Noop)?;
        self.write_com_method(
            vtable,
            0x20,
            "IDirectSound",
            "GetSpeakerConfig",
            2,
            ComAction::Noop,
        )?;
        self.write_com_method(
            vtable,
            0x24,
            "IDirectSound",
            "SetSpeakerConfig",
            2,
            ComAction::Noop,
        )?;
        self.write_com_method(
            vtable,
            0x28,
            "IDirectSound",
            "Initialize",
            2,
            ComAction::Noop,
        )?;
        Ok(object)
    }

    fn create_direct_draw_clipper_object(&mut self) -> Result<u32> {
        let (object, vtable) = self.create_com_object(ComObjectKind::DirectDrawClipper, 0x24)?;
        self.write_iunknown_methods(vtable, "IDirectDrawClipper")?;
        self.write_com_method(
            vtable,
            0x20,
            "IDirectDrawClipper",
            "SetHWnd",
            3,
            ComAction::Noop,
        )?;
        Ok(object)
    }

    fn create_direct_sound_buffer_object(&mut self, desc_va: u32) -> Result<u32> {
        let buffer = self.sound_buffer_from_desc(desc_va)?;
        let memory_va = buffer.memory_va;
        let (object, vtable) = self.create_com_object(ComObjectKind::DirectSoundBuffer, 0x54)?;
        self.write_iunknown_methods(vtable, "IDirectSoundBuffer")?;
        self.write_com_method(
            vtable,
            0x0C,
            "IDirectSoundBuffer",
            "GetCaps",
            2,
            ComAction::SoundBufferGetCaps,
        )?;
        self.write_com_method(
            vtable,
            0x10,
            "IDirectSoundBuffer",
            "GetCurrentPosition",
            3,
            ComAction::SoundBufferGetCurrentPosition,
        )?;
        self.write_com_method(
            vtable,
            0x14,
            "IDirectSoundBuffer",
            "GetFormat",
            4,
            ComAction::SoundBufferGetFormat,
        )?;
        self.write_com_method(
            vtable,
            0x18,
            "IDirectSoundBuffer",
            "GetVolume",
            2,
            ComAction::Noop,
        )?;
        self.write_com_method(
            vtable,
            0x1C,
            "IDirectSoundBuffer",
            "GetPan",
            2,
            ComAction::Noop,
        )?;
        self.write_com_method(
            vtable,
            0x20,
            "IDirectSoundBuffer",
            "GetFrequency",
            2,
            ComAction::Noop,
        )?;
        self.write_com_method(
            vtable,
            0x24,
            "IDirectSoundBuffer",
            "GetStatus",
            2,
            ComAction::SoundBufferGetStatus,
        )?;
        self.write_com_method(
            vtable,
            0x28,
            "IDirectSoundBuffer",
            "Initialize",
            3,
            ComAction::Noop,
        )?;
        self.write_com_method(
            vtable,
            0x2C,
            "IDirectSoundBuffer",
            "Lock",
            8,
            ComAction::SoundBufferLock,
        )?;
        self.write_com_method(
            vtable,
            0x30,
            "IDirectSoundBuffer",
            "Play",
            4,
            ComAction::SoundBufferPlay,
        )?;
        self.write_com_method(
            vtable,
            0x34,
            "IDirectSoundBuffer",
            "SetCurrentPosition",
            2,
            ComAction::SoundBufferSetCurrentPosition,
        )?;
        self.write_com_method(
            vtable,
            0x38,
            "IDirectSoundBuffer",
            "SetFormat",
            2,
            ComAction::SoundBufferSetFormat,
        )?;
        self.write_com_method(
            vtable,
            0x3C,
            "IDirectSoundBuffer",
            "SetVolume",
            2,
            ComAction::SoundBufferSetVolume,
        )?;
        self.write_com_method(
            vtable,
            0x40,
            "IDirectSoundBuffer",
            "SetPan",
            2,
            ComAction::SoundBufferSetPan,
        )?;
        self.write_com_method(
            vtable,
            0x44,
            "IDirectSoundBuffer",
            "SetFrequency",
            2,
            ComAction::SoundBufferSetFrequency,
        )?;
        self.write_com_method(
            vtable,
            0x48,
            "IDirectSoundBuffer",
            "Stop",
            1,
            ComAction::SoundBufferStop,
        )?;
        self.write_com_method(
            vtable,
            0x4C,
            "IDirectSoundBuffer",
            "Unlock",
            5,
            ComAction::SoundBufferUnlock,
        )?;
        self.write_com_method(
            vtable,
            0x50,
            "IDirectSoundBuffer",
            "Restore",
            1,
            ComAction::SoundBufferRestore,
        )?;
        self.runtime.sound_buffers.insert(object, buffer);
        self.register_com_allocation(object, memory_va);
        Ok(object)
    }

    fn sound_buffer_from_desc(&mut self, desc_va: u32) -> Result<VirtualSoundBuffer> {
        let flags = if desc_va != 0 {
            self.image.read_u32_va(desc_va + 4).unwrap_or(0)
        } else {
            0
        };
        let buffer_bytes = if desc_va != 0 {
            self.image.read_u32_va(desc_va + 8).unwrap_or(0)
        } else {
            0
        };
        let format_va = if desc_va != 0 {
            self.image.read_u32_va(desc_va + 16).unwrap_or(0)
        } else {
            0
        };
        let format = if format_va != 0 {
            self.read_sound_format(format_va)?
        } else {
            SoundFormat::default_pcm()
        };
        let memory_va = if buffer_bytes != 0 {
            self.alloc_heap(buffer_bytes as usize, 4)?
        } else {
            0
        };
        if memory_va != 0 {
            self.write_zeroes(memory_va, buffer_bytes as usize)?;
        }
        Ok(VirtualSoundBuffer {
            flags,
            data: vec![0; buffer_bytes as usize],
            memory_va,
            cursor: 0,
            play_started_cursor: 0,
            play_started_tick: 0,
            playing: false,
            looping: false,
            last_play_frame: 0,
            last_stop_frame: 0,
            volume: 0,
            pan: 0,
            frequency: format.samples_per_sec,
            format,
            last_lock: None,
            pcm_revision: 1,
            pcm_uploaded_revision: None,
        })
    }

    fn read_sound_format(&self, format_va: u32) -> Result<SoundFormat> {
        let format_tag = self.image.read_u16_va(format_va)?;
        let channels = self.image.read_u16_va(format_va + 2)?.max(1);
        let samples_per_sec = self.image.read_u32_va(format_va + 4)?.max(1);
        let avg_bytes_per_sec = self.image.read_u32_va(format_va + 8)?;
        let block_align = self.image.read_u16_va(format_va + 12)?.max(1);
        let bits_per_sample = self.image.read_u16_va(format_va + 14)?;
        Ok(SoundFormat {
            format_tag,
            channels,
            samples_per_sec,
            avg_bytes_per_sec,
            block_align,
            bits_per_sample,
        })
    }

    fn write_sound_format(&mut self, format_va: u32, format: &SoundFormat) -> Result<()> {
        self.image
            .write_bytes_va(format_va, &format.format_tag.to_le_bytes())?;
        self.image
            .write_bytes_va(format_va + 2, &format.channels.to_le_bytes())?;
        self.image
            .write_u32_va(format_va + 4, format.samples_per_sec)?;
        self.image
            .write_u32_va(format_va + 8, format.avg_bytes_per_sec)?;
        self.image
            .write_bytes_va(format_va + 12, &format.block_align.to_le_bytes())?;
        self.image
            .write_bytes_va(format_va + 14, &format.bits_per_sample.to_le_bytes())?;
        self.image
            .write_bytes_va(format_va + 16, &0u16.to_le_bytes())
    }

    fn write_sound_buffer_caps(&mut self, object: u32, caps_va: u32) -> Result<()> {
        let Some(buffer) = self.runtime.sound_buffers.get(&object) else {
            return Ok(());
        };
        let caps = buffer.caps();
        self.image.write_u32_va(caps_va, caps.size)?;
        self.image.write_u32_va(caps_va + 4, caps.flags)?;
        self.image.write_u32_va(caps_va + 8, caps.buffer_bytes)?;
        self.image
            .write_u32_va(caps_va + 12, caps.unlock_transfer_rate)?;
        self.image
            .write_u32_va(caps_va + 16, caps.play_cpu_overhead)
    }

    fn advance_virtual_cpu_time(&mut self, steps: usize) {
        if steps == 0 {
            return;
        }
        let total = self.runtime.cpu_time_step_remainder.saturating_add(steps);
        let elapsed_ms = total / CPU_STEPS_PER_VIRTUAL_MS;
        self.runtime.cpu_time_step_remainder = total % CPU_STEPS_PER_VIRTUAL_MS;
        if elapsed_ms == 0 {
            return;
        }
        self.runtime.tick_count = self.runtime.tick_count.wrapping_add(elapsed_ms as u32);
        self.update_all_sound_buffer_playback();
    }

    fn update_all_sound_buffer_playback(&mut self) {
        let objects = self
            .runtime
            .sound_buffers
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for object in objects {
            self.update_sound_buffer_playback(object);
        }
        self.clear_stale_completed_sound_manager_slots();
    }

    fn update_sound_buffer_playback(&mut self, object: u32) {
        let Some(buffer) = self.runtime.sound_buffers.get(&object) else {
            return;
        };
        match buffer.playback_advance_at(self.runtime.tick_count) {
            SoundPlaybackAdvance::Inactive => {}
            SoundPlaybackAdvance::Complete => self.complete_sound_buffer_playback(object),
            SoundPlaybackAdvance::Cursor(cursor) => {
                if let Some(buffer) = self.runtime.sound_buffers.get_mut(&object) {
                    buffer.cursor = cursor;
                }
            }
        }
    }

    fn complete_sound_buffer_playback(&mut self, object: u32) {
        if let Some(buffer) = self.runtime.sound_buffers.get_mut(&object)
            && (buffer.playing || buffer.looping || buffer.cursor != 0)
        {
            buffer.stop(self.runtime.frame_counter);
        }
    }

    fn clear_stale_completed_sound_manager_slots(&mut self) {
        for index in 0..SOUND_MANAGER_SLOT_COUNT {
            let slot = SOUND_MANAGER_SLOT_BASE + index * SOUND_MANAGER_SLOT_STRIDE;
            let object = self.image.read_u32_va(slot).unwrap_or(0);
            if object == 0 {
                continue;
            }
            let Some(buffer) = self.runtime.sound_buffers.get(&object) else {
                continue;
            };
            if buffer.playing || buffer.looping || buffer.last_stop_frame == 0 {
                continue;
            }
            if self
                .runtime
                .frame_counter
                .saturating_sub(buffer.last_stop_frame)
                < SOUND_MANAGER_STALE_COMPLETED_SLOT_FRAMES
            {
                continue;
            }

            let _ = self.image.write_u32_va(slot, 0);
            let _ = self
                .image
                .write_bytes_va(slot + SOUND_MANAGER_SLOT_SOUND_ID, &0xFFFFu16.to_le_bytes());
            let _ = self
                .image
                .write_bytes_va(slot + SOUND_MANAGER_SLOT_VARIANT, &0xFFFFu16.to_le_bytes());
            let _ = self
                .image
                .write_bytes_va(slot + SOUND_MANAGER_SLOT_ACTIVE, &0u16.to_le_bytes());
        }
    }

    fn sound_buffer_status(&mut self, object: u32) -> u32 {
        self.update_sound_buffer_playback(object);
        let Some(buffer) = self.runtime.sound_buffers.get(&object) else {
            return 0;
        };
        buffer.status_bits()
    }

    fn write_sound_format_for_buffer(
        &mut self,
        object: u32,
        format_va: u32,
        format_size: u32,
        written_va: u32,
    ) -> Result<()> {
        let Some(format) = self
            .runtime
            .sound_buffers
            .get(&object)
            .map(|buffer| buffer.format.clone())
        else {
            return Ok(());
        };
        let required = SoundFormat::encoded_size();
        if written_va != 0 {
            self.image.write_u32_va(written_va, required)?;
        }
        if format_va != 0 && format_size >= required {
            self.write_sound_format(format_va, &format)?;
        }
        Ok(())
    }

    fn lock_sound_buffer(&mut self, args: &[u32]) -> Result<String> {
        let object = args[0];
        let Some(buffer) = self.runtime.sound_buffers.get_mut(&object) else {
            return Ok(format!("lock ignored unknown sound buffer 0x{object:08X}"));
        };
        let size = buffer.data.len() as u32;
        if size == 0 || buffer.memory_va == 0 {
            for ptr in args.iter().skip(3).take(4).copied().filter(|ptr| *ptr != 0) {
                self.image.write_u32_va(ptr, 0)?;
            }
            return Ok(format!("locked empty sound buffer 0x{object:08X}"));
        }

        let flags = args.get(7).copied().unwrap_or(0);
        let offset_arg = args.get(1).copied().unwrap_or(0);
        let bytes_arg = args.get(2).copied().unwrap_or(0);
        let entire_buffer = flags & DSBLOCK_ENTIREBUFFER != 0;
        let Some(lock) = buffer.lock_region(offset_arg, bytes_arg, entire_buffer) else {
            for ptr in args.iter().skip(3).take(4).copied().filter(|ptr| *ptr != 0) {
                self.image.write_u32_va(ptr, 0)?;
            }
            return Ok(format!("locked empty sound buffer 0x{object:08X}"));
        };

        if args.get(3).copied().unwrap_or(0) != 0 {
            self.image.write_u32_va(args[3], lock.ptr1)?;
        }
        if args.get(4).copied().unwrap_or(0) != 0 {
            self.image.write_u32_va(args[4], lock.bytes1)?;
        }
        if args.get(5).copied().unwrap_or(0) != 0 {
            self.image.write_u32_va(args[5], lock.ptr2)?;
        }
        if args.get(6).copied().unwrap_or(0) != 0 {
            self.image.write_u32_va(args[6], lock.bytes2)?;
        }
        buffer.last_lock = Some(lock);
        let requested = lock.bytes1 + lock.bytes2;
        Ok(format!(
            "locked sound buffer 0x{object:08X} offset={} bytes={requested} split={}+{}",
            lock.offset1, lock.bytes1, lock.bytes2
        ))
    }

    fn unlock_sound_buffer(&mut self, args: &[u32]) -> Result<String> {
        let object = args[0];
        let Some(lock) = self
            .runtime
            .sound_buffers
            .get(&object)
            .and_then(|buffer| buffer.last_lock)
        else {
            return Ok(format!(
                "unlock ignored unknown sound buffer 0x{object:08X}"
            ));
        };

        let mut chunk1 = Vec::new();
        let mut chunk2 = Vec::new();
        let ptr1 = args.get(1).copied().unwrap_or(0);
        let bytes1 = args.get(2).copied().unwrap_or(0).min(lock.bytes1);
        let ptr2 = args.get(3).copied().unwrap_or(0);
        let bytes2 = args.get(4).copied().unwrap_or(0).min(lock.bytes2);
        if ptr1 != 0 && bytes1 != 0 {
            chunk1 = self.image.read_bytes_va(ptr1, bytes1 as usize)?;
        }
        if ptr2 != 0 && bytes2 != 0 {
            chunk2 = self.image.read_bytes_va(ptr2, bytes2 as usize)?;
        }

        if let Some(buffer) = self.runtime.sound_buffers.get_mut(&object) {
            buffer.apply_unlock_chunks(lock, ptr1, &chunk1, ptr2, &chunk2);
        }
        Ok(format!(
            "unlocked sound buffer 0x{object:08X} bytes={bytes1}+{bytes2}"
        ))
    }

    fn play_sound_buffer(&mut self, object: u32, flags: u32) -> Result<String> {
        let Some(buffer) = self.runtime.sound_buffers.get_mut(&object) else {
            return Ok(format!("play ignored unknown sound buffer 0x{object:08X}"));
        };
        let looped = flags & DSBPLAY_LOOPING != 0;
        let Some(payload) = buffer.pcm_playback_payload(looped) else {
            return Ok(format!(
                "play ignored empty/primary sound buffer 0x{object:08X}"
            ));
        };
        let upload = (buffer.pcm_uploaded_revision != Some(payload.revision)).then(|| {
            buffer.pcm_uploaded_revision = Some(payload.revision);
            AudioEvent::PcmBuffer {
                frame_counter: self.runtime.frame_counter,
                object,
                revision: payload.revision,
                sample_rate: payload.sample_rate,
                channels: payload.channels,
                bits_per_sample: payload.bits_per_sample,
                data: buffer.data.clone(),
            }
        });
        let buffer_len = buffer.data.len();
        let format_channels = buffer.format.channels;
        let format_rate = buffer.effective_sample_rate();
        let format_bits = buffer.format.bits_per_sample;
        buffer.start_playback(looped, self.runtime.tick_count, self.runtime.frame_counter);
        if let Some(upload) = upload {
            self.runtime.audio_events.push(upload);
        }
        self.runtime.audio_events.push(AudioEvent::Pcm {
            frame_counter: self.runtime.frame_counter,
            object,
            revision: payload.revision,
            volume: payload.volume,
            pan: payload.pan,
            looped: payload.looped,
            cursor: payload.cursor,
        });
        Ok(format!(
            "queued PCM sound buffer 0x{object:08X} bytes={} format={}ch/{}Hz/{}bit flags=0x{flags:08X}",
            buffer_len, format_channels, format_rate, format_bits
        ))
    }

    fn stop_sound_buffer(&mut self, object: u32) {
        if let Some(buffer) = self.runtime.sound_buffers.get_mut(&object) {
            buffer.stop(self.runtime.frame_counter);
        }
        self.runtime.audio_events.push(AudioEvent::PcmStop {
            frame_counter: self.runtime.frame_counter,
            object,
        });
    }

    fn create_direct_draw_surface_object(&mut self, desc_va: u32) -> Result<u32> {
        let (object, vtable) = self.create_com_object(ComObjectKind::DirectDrawSurface, 0x90)?;
        self.write_iunknown_methods(vtable, "IDirectDrawSurface")?;
        self.write_com_method(
            vtable,
            0x14,
            "IDirectDrawSurface",
            "Blt",
            6,
            ComAction::SurfaceBlt,
        )?;
        self.write_com_method(
            vtable,
            0x1C,
            "IDirectDrawSurface",
            "BltFast",
            6,
            ComAction::SurfaceBltFast,
        )?;
        self.write_com_method(
            vtable,
            0x2C,
            "IDirectDrawSurface",
            "Flip",
            3,
            ComAction::SurfaceFlip,
        )?;
        self.write_com_method(
            vtable,
            0x30,
            "IDirectDrawSurface",
            "GetAttachedSurface",
            3,
            ComAction::SurfaceGetAttachedSurface,
        )?;
        self.write_com_method(
            vtable,
            0x44,
            "IDirectDrawSurface",
            "GetDC",
            2,
            ComAction::SurfaceGetDc,
        )?;
        self.write_com_method(
            vtable,
            0x58,
            "IDirectDrawSurface",
            "GetSurfaceDesc",
            2,
            ComAction::SurfaceGetSurfaceDesc,
        )?;
        self.write_com_method(
            vtable,
            0x64,
            "IDirectDrawSurface",
            "Lock",
            5,
            ComAction::SurfaceLock,
        )?;
        self.write_com_method(
            vtable,
            0x68,
            "IDirectDrawSurface",
            "ReleaseDC",
            2,
            ComAction::SurfaceReleaseDc,
        )?;
        self.write_com_method(
            vtable,
            0x70,
            "IDirectDrawSurface",
            "SetClipper",
            2,
            ComAction::Noop,
        )?;
        self.write_com_method(
            vtable,
            0x74,
            "IDirectDrawSurface",
            "SetColorKey",
            3,
            ComAction::SurfaceSetColorKey,
        )?;
        self.write_com_method(
            vtable,
            0x7C,
            "IDirectDrawSurface",
            "SetPalette",
            2,
            ComAction::SurfaceSetPalette,
        )?;
        self.write_com_method(
            vtable,
            0x80,
            "IDirectDrawSurface",
            "Unlock",
            2,
            ComAction::SurfaceUnlock,
        )?;
        let surface = self.surface_from_desc(desc_va)?;
        self.register_com_allocation(object, surface.memory_va);
        self.runtime.surfaces.insert(object, surface);
        Ok(object)
    }

    fn create_attached_surface_object(&mut self, parent: u32) -> Result<u32> {
        let surface = self
            .runtime
            .surfaces
            .get(&parent)
            .cloned()
            .unwrap_or_else(|| self.default_surface(DDSCAPS_BACKBUFFER));
        let (object, vtable) = self.create_com_object(ComObjectKind::DirectDrawSurface, 0x90)?;
        self.write_iunknown_methods(vtable, "IDirectDrawSurface")?;
        self.write_com_method(
            vtable,
            0x14,
            "IDirectDrawSurface",
            "Blt",
            6,
            ComAction::SurfaceBlt,
        )?;
        self.write_com_method(
            vtable,
            0x1C,
            "IDirectDrawSurface",
            "BltFast",
            6,
            ComAction::SurfaceBltFast,
        )?;
        self.write_com_method(
            vtable,
            0x2C,
            "IDirectDrawSurface",
            "Flip",
            3,
            ComAction::SurfaceFlip,
        )?;
        self.write_com_method(
            vtable,
            0x30,
            "IDirectDrawSurface",
            "GetAttachedSurface",
            3,
            ComAction::SurfaceGetAttachedSurface,
        )?;
        self.write_com_method(
            vtable,
            0x44,
            "IDirectDrawSurface",
            "GetDC",
            2,
            ComAction::SurfaceGetDc,
        )?;
        self.write_com_method(
            vtable,
            0x58,
            "IDirectDrawSurface",
            "GetSurfaceDesc",
            2,
            ComAction::SurfaceGetSurfaceDesc,
        )?;
        self.write_com_method(
            vtable,
            0x64,
            "IDirectDrawSurface",
            "Lock",
            5,
            ComAction::SurfaceLock,
        )?;
        self.write_com_method(
            vtable,
            0x68,
            "IDirectDrawSurface",
            "ReleaseDC",
            2,
            ComAction::SurfaceReleaseDc,
        )?;
        self.write_com_method(
            vtable,
            0x70,
            "IDirectDrawSurface",
            "SetClipper",
            2,
            ComAction::Noop,
        )?;
        self.write_com_method(
            vtable,
            0x74,
            "IDirectDrawSurface",
            "SetColorKey",
            3,
            ComAction::SurfaceSetColorKey,
        )?;
        self.write_com_method(
            vtable,
            0x7C,
            "IDirectDrawSurface",
            "SetPalette",
            2,
            ComAction::SurfaceSetPalette,
        )?;
        self.write_com_method(
            vtable,
            0x80,
            "IDirectDrawSurface",
            "Unlock",
            2,
            ComAction::SurfaceUnlock,
        )?;
        let mut attached = surface;
        attached.caps = (attached.caps & !DDSCAPS_PRIMARYSURFACE) | DDSCAPS_BACKBUFFER;
        attached.memory_va = self.alloc_heap(attached.pixel_len()?, 4)?;
        attached.attached_surface = Some(parent);
        self.write_zeroes(attached.memory_va, attached.pixel_len()?)?;
        self.register_com_allocation(object, attached.memory_va);
        self.runtime.surfaces.insert(object, attached);
        if let Some(parent_surface) = self.runtime.surfaces.get_mut(&parent) {
            parent_surface.attached_surface = Some(object);
        }
        Ok(object)
    }

    fn surface_from_desc(&mut self, desc_va: u32) -> Result<VirtualSurface> {
        let desc_size = if desc_va != 0 {
            self.image.read_u32_va(desc_va).unwrap_or(0)
        } else {
            0
        };
        let flags = if desc_va != 0 {
            self.image.read_u32_va(desc_va + 4).unwrap_or(0)
        } else {
            0
        };
        let mut width = if flags & DDSD_WIDTH != 0 {
            self.image.read_u32_va(desc_va + 12).unwrap_or(0)
        } else {
            0
        };
        let mut height = if flags & DDSD_HEIGHT != 0 {
            self.image.read_u32_va(desc_va + 8).unwrap_or(0)
        } else {
            0
        };
        let mut bpp = if flags & DDSD_PIXELFORMAT != 0 {
            self.image
                .read_u32_va(desc_va + 0x54)
                .unwrap_or(self.runtime.display_bpp)
        } else {
            self.runtime.display_bpp
        };
        if bpp == 0 {
            bpp = 8;
        }
        if width == 0 {
            width = self.runtime.display_width;
        }
        if height == 0 {
            height = self.runtime.display_height;
        }
        let row_bytes = width.saturating_mul(bytes_per_pixel_for_bpp(bpp));
        let mut pitch = if flags & DDSD_PITCH != 0 {
            self.image.read_u32_va(desc_va + 16).unwrap_or(0)
        } else {
            0
        };
        if pitch < row_bytes {
            pitch = row_bytes;
        }
        let caps = if desc_va != 0 && desc_size >= 0x6c {
            self.image.read_u32_va(desc_va + 0x68).unwrap_or(0)
        } else {
            0
        };
        let mut surface = VirtualSurface {
            width,
            height,
            bpp,
            pitch,
            caps,
            memory_va: 0,
            desc_flags: flags,
            palette: None,
            dirty: None,
            attached_surface: None,
            source_color_key: None,
        };
        surface.memory_va = self.alloc_heap(surface.pixel_len()?, 4)?;
        self.write_zeroes(surface.memory_va, surface.pixel_len()?)?;
        Ok(surface)
    }

    fn default_surface(&self, caps: u32) -> VirtualSurface {
        let width = self.runtime.display_width;
        let height = self.runtime.display_height;
        let bpp = self.runtime.display_bpp.max(8);
        VirtualSurface {
            width,
            height,
            bpp,
            pitch: width.saturating_mul(bytes_per_pixel_for_bpp(bpp)),
            caps,
            memory_va: 0,
            desc_flags: DDSD_CAPS | DDSD_HEIGHT | DDSD_WIDTH | DDSD_PITCH | DDSD_PIXELFORMAT,
            palette: None,
            dirty: None,
            attached_surface: None,
            source_color_key: None,
        }
    }

    fn write_surface_desc_for_object(
        &mut self,
        object: u32,
        desc_va: u32,
        lock_rect_va: Option<u32>,
    ) -> Result<()> {
        let Some(surface) = self.runtime.surfaces.get(&object).cloned() else {
            return Ok(());
        };
        let bounds = surface.bounds();
        let rect = match lock_rect_va {
            Some(rect_va) if rect_va != 0 => self.read_rect(rect_va, bounds)?,
            _ => bounds,
        };
        let bytes_per_pixel = bytes_per_pixel_for_bpp(surface.bpp);
        let lp_surface = surface
            .memory_va
            .saturating_add(rect.top.saturating_mul(surface.pitch))
            .saturating_add(rect.left.saturating_mul(bytes_per_pixel));
        self.write_surface_desc(desc_va, &surface, rect, lp_surface)
    }

    fn write_surface_desc(
        &mut self,
        desc_va: u32,
        surface: &VirtualSurface,
        rect: SurfaceRect,
        lp_surface: u32,
    ) -> Result<()> {
        let requested_size = self.image.read_u32_va(desc_va).unwrap_or(0x6c);
        let size = requested_size.clamp(0x6c, 0x7c);
        self.write_zeroes(desc_va, size as usize)?;
        self.image.write_u32_va(desc_va, size)?;
        self.image.write_u32_va(
            desc_va + 4,
            surface.desc_flags
                | DDSD_CAPS
                | DDSD_HEIGHT
                | DDSD_WIDTH
                | DDSD_PITCH
                | DDSD_LPSURFACE
                | DDSD_PIXELFORMAT,
        )?;
        self.image
            .write_u32_va(desc_va + 8, rect.bottom.saturating_sub(rect.top))?;
        self.image
            .write_u32_va(desc_va + 12, rect.right.saturating_sub(rect.left))?;
        self.image.write_u32_va(desc_va + 16, surface.pitch)?;
        self.image.write_u32_va(desc_va + 0x24, lp_surface)?;
        self.image.write_u32_va(desc_va + 0x48, 0x20)?;
        let pixel_flags = if surface.bpp <= 8 {
            DDPF_PALETTEINDEXED8
        } else {
            DDPF_RGB
        };
        self.image.write_u32_va(desc_va + 0x4c, pixel_flags)?;
        self.image.write_u32_va(desc_va + 0x54, surface.bpp)?;
        self.image.write_u32_va(desc_va + 0x68, surface.caps)?;
        Ok(())
    }

    fn fill_surface_rect(&mut self, object: u32, rect_va: u32, color: u32) -> Result<()> {
        let Some(surface) = self.runtime.surfaces.get(&object).cloned() else {
            return Ok(());
        };
        let rect = if rect_va != 0 {
            self.read_rect(rect_va, surface.bounds())?
        } else {
            surface.bounds()
        };
        self.fill_surface_rect_resolved(object, rect, color)
    }

    fn fill_surface_rect_resolved(
        &mut self,
        object: u32,
        rect: SurfaceRect,
        color: u32,
    ) -> Result<()> {
        let Some(surface) = self.runtime.surfaces.get(&object).cloned() else {
            return Ok(());
        };
        let bounds = surface.bounds();
        let rect = SurfaceRect {
            left: rect.left.min(bounds.right),
            top: rect.top.min(bounds.bottom),
            right: rect.right.min(bounds.right),
            bottom: rect.bottom.min(bounds.bottom),
        }
        .normalized();
        let bytes_per_pixel = bytes_per_pixel_for_bpp(surface.bpp);
        let row_len = rect
            .right
            .saturating_sub(rect.left)
            .saturating_mul(bytes_per_pixel) as usize;
        if row_len == 0 {
            return Ok(());
        }
        let row = if surface.bpp <= 8 {
            vec![color as u8; row_len]
        } else {
            let color_bytes = color.to_le_bytes();
            let mut row = Vec::with_capacity(row_len);
            while row.len() < row_len {
                row.extend_from_slice(&color_bytes[..bytes_per_pixel as usize]);
            }
            row.truncate(row_len);
            row
        };
        for y in rect.top..rect.bottom {
            let dst = surface
                .memory_va
                .saturating_add(y.saturating_mul(surface.pitch))
                .saturating_add(rect.left.saturating_mul(bytes_per_pixel));
            self.image.write_bytes_va(dst, &row)?;
        }
        self.remove_text_draws_in_rect(object, rect, TextRemovalMode::Intersecting);
        self.mark_surface_dirty(object, rect);
        Ok(())
    }

    fn copy_surface_rect(
        &mut self,
        dst_object: u32,
        dst_rect_va: u32,
        src_object: u32,
        src_rect_va: u32,
        flags: u32,
        override_key: Option<SurfaceColorKey>,
    ) -> Result<()> {
        let Some(dst) = self.runtime.surfaces.get(&dst_object).cloned() else {
            return Ok(());
        };
        let dst_rect = if dst_rect_va != 0 {
            self.read_rect(dst_rect_va, dst.bounds())?
        } else {
            dst.bounds()
        };
        self.copy_surface_rect_inner(
            dst_object,
            dst_rect,
            src_object,
            src_rect_va,
            flags,
            override_key,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_surface_rect_to_resolved(
        &mut self,
        dst_object: u32,
        x: u32,
        y: u32,
        src_object: u32,
        src_rect_va: u32,
        flags: u32,
        override_key: Option<SurfaceColorKey>,
    ) -> Result<SurfaceRect> {
        let Some(src) = self.runtime.surfaces.get(&src_object).cloned() else {
            return Ok(SurfaceRect::default());
        };
        let src_rect = if src_rect_va != 0 {
            self.read_rect(src_rect_va, src.bounds())?
        } else {
            src.bounds()
        };
        let dst_rect = SurfaceRect {
            left: x,
            top: y,
            right: x.saturating_add(src_rect.right.saturating_sub(src_rect.left)),
            bottom: y.saturating_add(src_rect.bottom.saturating_sub(src_rect.top)),
        };
        self.copy_surface_rect_inner_resolved(
            dst_object,
            dst_rect,
            src_object,
            src_rect,
            flags,
            override_key,
        )?;
        Ok(src_rect)
    }

    fn flip_surface(&mut self, object: u32) -> Result<bool> {
        let Some(primary) = self.runtime.surfaces.get(&object).cloned() else {
            return Ok(false);
        };
        let Some(attached) = primary.attached_surface else {
            return Ok(false);
        };
        self.copy_surface_rect_inner(object, primary.bounds(), attached, 0, 0, None)?;
        Ok(true)
    }

    fn copy_surface_rect_inner(
        &mut self,
        dst_object: u32,
        dst_rect: SurfaceRect,
        src_object: u32,
        src_rect_va: u32,
        flags: u32,
        override_key: Option<SurfaceColorKey>,
    ) -> Result<()> {
        let Some(src) = self.runtime.surfaces.get(&src_object).cloned() else {
            return Ok(());
        };
        let src_rect = if src_rect_va != 0 {
            self.read_rect(src_rect_va, src.bounds())?
        } else {
            src.bounds()
        };
        self.copy_surface_rect_inner_resolved(
            dst_object,
            dst_rect,
            src_object,
            src_rect,
            flags,
            override_key,
        )
    }

    fn copy_surface_rect_inner_resolved(
        &mut self,
        dst_object: u32,
        dst_rect: SurfaceRect,
        src_object: u32,
        src_rect: SurfaceRect,
        flags: u32,
        override_key: Option<SurfaceColorKey>,
    ) -> Result<()> {
        let Some(dst) = self.runtime.surfaces.get(&dst_object).cloned() else {
            return Ok(());
        };
        let Some(src) = self.runtime.surfaces.get(&src_object).cloned() else {
            return Ok(());
        };
        let bytes_per_pixel =
            bytes_per_pixel_for_bpp(dst.bpp).min(bytes_per_pixel_for_bpp(src.bpp));
        let src_width = src_rect.right.saturating_sub(src_rect.left);
        let src_height = src_rect.bottom.saturating_sub(src_rect.top);
        let dst_width = dst_rect
            .right
            .saturating_sub(dst_rect.left)
            .min(dst.width.saturating_sub(dst_rect.left));
        let dst_height = dst_rect
            .bottom
            .saturating_sub(dst_rect.top)
            .min(dst.height.saturating_sub(dst_rect.top));
        if src_width == 0 || src_height == 0 || dst_width == 0 || dst_height == 0 {
            return Ok(());
        }
        let src_row_len = src_width.saturating_mul(bytes_per_pixel) as usize;
        let dst_row_len = dst_width.saturating_mul(bytes_per_pixel) as usize;
        let source_color_key = Self::source_color_key_for_copy(&src, flags, override_key);
        let copied_dst_rect = SurfaceRect {
            left: dst_rect.left,
            top: dst_rect.top,
            right: dst_rect.left.saturating_add(dst_width),
            bottom: dst_rect.top.saturating_add(dst_height),
        };
        let copied_text_draws =
            self.translated_text_draws_for_copy(src_object, src_rect, dst_object, copied_dst_rect);

        for row in 0..dst_height {
            let src_y = src_rect.top.saturating_add(
                ((row as u64).saturating_mul(src_height as u64) / dst_height as u64) as u32,
            );
            let src_addr = src
                .memory_va
                .saturating_add(src_y.saturating_mul(src.pitch))
                .saturating_add(src_rect.left.saturating_mul(bytes_per_pixel));
            let dst_addr = dst
                .memory_va
                .saturating_add(dst_rect.top.saturating_add(row).saturating_mul(dst.pitch))
                .saturating_add(dst_rect.left.saturating_mul(bytes_per_pixel));
            let src_bytes = self.image.read_bytes_va(src_addr, src_row_len)?;
            if let Some(color_key) = source_color_key
                && bytes_per_pixel == 1
                && src_width == dst_width
            {
                self.write_keyed_8bpp_row_runs(dst_addr, &src_bytes, color_key)?;
                continue;
            }
            let mut dst_bytes = if source_color_key.is_some() {
                self.image.read_bytes_va(dst_addr, dst_row_len)?
            } else {
                vec![0; dst_row_len]
            };
            for column in 0..dst_width {
                let src_x =
                    ((column as u64).saturating_mul(src_width as u64) / dst_width as u64) as u32;
                let src_offset = src_x.saturating_mul(bytes_per_pixel) as usize;
                let dst_offset = column.saturating_mul(bytes_per_pixel) as usize;
                let pixel = &src_bytes[src_offset..src_offset + bytes_per_pixel as usize];
                if let Some(color_key) = source_color_key {
                    let value = Self::pixel_value(pixel);
                    if value >= color_key.low && value <= color_key.high {
                        continue;
                    }
                }
                dst_bytes[dst_offset..dst_offset + bytes_per_pixel as usize].copy_from_slice(pixel);
            }
            self.image.write_bytes_va(dst_addr, &dst_bytes)?;
        }
        if self.has_text_draws_intersecting(dst_object, copied_dst_rect) {
            let removal_mode =
                self.text_removal_mode_for_copy(&src, src_rect, bytes_per_pixel, source_color_key)?;
            self.remove_text_draws_in_rect(dst_object, copied_dst_rect, removal_mode);
        }
        for draw in copied_text_draws {
            self.record_text_draw(
                draw.surface,
                draw.x,
                draw.y,
                draw.colorref,
                draw.font(),
                draw.bytes,
                None,
            );
        }
        self.mark_surface_dirty(dst_object, copied_dst_rect);
        Ok(())
    }

    fn write_keyed_8bpp_row_runs(
        &mut self,
        dst_addr: u32,
        bytes: &[u8],
        color_key: SurfaceColorKey,
    ) -> Result<()> {
        let mut index = 0usize;
        while index < bytes.len() {
            while index < bytes.len() {
                let value = bytes[index] as u32;
                if value < color_key.low || value > color_key.high {
                    break;
                }
                index += 1;
            }
            let start = index;
            while index < bytes.len() {
                let value = bytes[index] as u32;
                if value >= color_key.low && value <= color_key.high {
                    break;
                }
                index += 1;
            }
            if start < index {
                self.image
                    .write_bytes_va(dst_addr.saturating_add(start as u32), &bytes[start..index])?;
            }
        }
        Ok(())
    }

    fn source_color_key_for_copy(
        src: &VirtualSurface,
        flags: u32,
        override_key: Option<SurfaceColorKey>,
    ) -> Option<SurfaceColorKey> {
        if flags & DDBLT_KEYSRCOVERRIDE != 0 {
            override_key
        } else if flags & (DDBLTFAST_SRCCOLORKEY | DDBLT_KEYSRC) != 0 {
            src.source_color_key
        } else {
            None
        }
    }

    fn read_bltfx_src_color_key(&self, flags: u32, fx: u32) -> Option<SurfaceColorKey> {
        if flags & DDBLT_KEYSRCOVERRIDE == 0 || fx == 0 {
            return None;
        }
        Some(SurfaceColorKey {
            low: self.image.read_u32_va(fx + 0x5c).ok()?,
            high: self.image.read_u32_va(fx + 0x60).ok()?,
        })
    }

    fn text_removal_mode_for_copy(
        &self,
        src: &VirtualSurface,
        src_rect: SurfaceRect,
        bytes_per_pixel: u32,
        source_color_key: Option<SurfaceColorKey>,
    ) -> Result<TextRemovalMode> {
        let Some(color_key) = source_color_key else {
            return Ok(TextRemovalMode::Intersecting);
        };
        if self.keyed_copy_mostly_opaque(src, src_rect, bytes_per_pixel, color_key)? {
            Ok(TextRemovalMode::Intersecting)
        } else {
            Ok(TextRemovalMode::CoveredOnly)
        }
    }

    fn keyed_copy_mostly_opaque(
        &self,
        src: &VirtualSurface,
        src_rect: SurfaceRect,
        bytes_per_pixel: u32,
        color_key: SurfaceColorKey,
    ) -> Result<bool> {
        let width = src_rect.right.saturating_sub(src_rect.left);
        let height = src_rect.bottom.saturating_sub(src_rect.top);
        let total = width.saturating_mul(height);
        if total == 0 {
            return Ok(false);
        }
        let stride = total.saturating_add(4095) / 4096;
        let mut sampled = 0u32;
        let mut opaque = 0u32;
        let mut index = 0u32;
        for row in 0..height {
            let src_addr = src
                .memory_va
                .saturating_add(src_rect.top.saturating_add(row).saturating_mul(src.pitch))
                .saturating_add(src_rect.left.saturating_mul(bytes_per_pixel));
            let row_len = width.saturating_mul(bytes_per_pixel) as usize;
            let bytes = self.image.read_bytes_va(src_addr, row_len)?;
            for pixel in 0..width as usize {
                if !index.is_multiple_of(stride) {
                    index = index.wrapping_add(1);
                    continue;
                }
                let src_offset = pixel.saturating_mul(bytes_per_pixel as usize);
                let value =
                    Self::pixel_value(&bytes[src_offset..src_offset + bytes_per_pixel as usize]);
                sampled = sampled.saturating_add(1);
                if value < color_key.low || value > color_key.high {
                    opaque = opaque.saturating_add(1);
                }
                index = index.wrapping_add(1);
            }
        }
        Ok(opaque.saturating_mul(100) >= sampled.saturating_mul(35))
    }

    fn copy_color_key_detail(
        &self,
        src_object: u32,
        flags: u32,
        override_key: Option<SurfaceColorKey>,
    ) -> String {
        let source_key = self
            .runtime
            .surfaces
            .get(&src_object)
            .and_then(|surface| surface.source_color_key);
        let applied = self
            .runtime
            .surfaces
            .get(&src_object)
            .and_then(|surface| Self::source_color_key_for_copy(surface, flags, override_key));
        let source = Self::format_color_key(source_key);
        let override_part = Self::format_color_key(override_key);
        let applied_part = Self::format_color_key(applied);
        format!(
            "srcColorKey={source} overrideColorKey={override_part} appliedColorKey={applied_part}"
        )
    }

    fn fast_color_key_detail(
        &self,
        src_object: u32,
        flags: u32,
        override_key: Option<SurfaceColorKey>,
    ) -> String {
        let source_key = self
            .runtime
            .surfaces
            .get(&src_object)
            .and_then(|surface| surface.source_color_key);
        let applied = if flags & DDBLT_KEYSRCOVERRIDE != 0 {
            override_key
        } else if flags & (DDBLTFAST_SRCCOLORKEY | DDBLT_KEYSRC) != 0 {
            source_key
        } else {
            None
        };
        format!(
            "srcColorKey={} appliedColorKey={}",
            Self::format_color_key(source_key),
            Self::format_color_key(applied)
        )
    }

    fn surface_rect_debug_label(&self, object: u32, rect_va: u32) -> String {
        let Some(surface) = self.runtime.surfaces.get(&object) else {
            return format!("surface-missing ptr=0x{rect_va:08X}");
        };
        if rect_va == 0 {
            return "full".to_string();
        }
        match self.read_rect(rect_va, surface.bounds()) {
            Ok(rect) => format!("{} ptr=0x{rect_va:08X}", rect.debug_label()),
            Err(err) => format!("unreadable ptr=0x{rect_va:08X} err={err}"),
        }
    }

    fn format_color_key(key: Option<SurfaceColorKey>) -> String {
        key.map(|key| format!("{}..{}", key.low, key.high))
            .unwrap_or_else(|| "none".to_string())
    }

    fn translated_text_draws_for_copy(
        &self,
        src_object: u32,
        src_rect: SurfaceRect,
        dst_object: u32,
        dst_rect: SurfaceRect,
    ) -> Vec<VirtualTextDraw> {
        let src_width = src_rect.right.saturating_sub(src_rect.left);
        let src_height = src_rect.bottom.saturating_sub(src_rect.top);
        let dst_width = dst_rect.right.saturating_sub(dst_rect.left);
        let dst_height = dst_rect.bottom.saturating_sub(dst_rect.top);
        if src_width == 0 || src_height == 0 || dst_width == 0 || dst_height == 0 {
            return Vec::new();
        }
        let full_display_copy = Self::rect_is_full_display(src_rect, src_width, src_height)
            && Self::rect_is_full_display(dst_rect, dst_width, dst_height);
        let stale_bottom_status_text =
            full_display_copy && self.source_draws_have_stale_bottom_status(src_object, src_rect);
        let source_has_dialogue_text =
            full_display_copy && self.source_draws_have_dialogue_text(src_object, src_rect);
        let scene_replaces_status_text = stale_bottom_status_text
            && (self.source_draws_replace_status_text(src_object, src_rect)
                || (!source_has_dialogue_text
                    && self.source_rect_has_low_pixel_variety(src_object, src_rect)));
        self.runtime
            .text_draws
            .iter()
            .filter(|draw| {
                draw.surface == src_object
                    && draw.origin_in_rect(src_rect)
                    && !Self::is_stale_bottom_status_draw_for_scene_copy(
                        draw,
                        self.runtime.frame_counter,
                        scene_replaces_status_text,
                    )
            })
            .map(|draw| VirtualTextDraw {
                frame_counter: self.runtime.frame_counter,
                surface: dst_object,
                x: dst_rect.left as i32
                    + Self::scale_offset(
                        draw.x.saturating_sub(src_rect.left as i32) as u32,
                        dst_width,
                        src_width,
                    ) as i32,
                y: dst_rect.top as i32
                    + Self::scale_offset(
                        draw.y.saturating_sub(src_rect.top as i32) as u32,
                        dst_height,
                        src_height,
                    ) as i32,
                colorref: draw.colorref,
                font_height: Self::scale_extent(draw.font_height, dst_height, src_height),
                font_width: Self::scale_extent(draw.font_width, dst_width, src_width),
                font_weight: draw.font_weight,
                bytes: draw.bytes.clone(),
            })
            .collect()
    }

    fn rect_is_full_display(rect: SurfaceRect, width: u32, height: u32) -> bool {
        rect.left == 0 && rect.top == 0 && width >= 640 && height >= 480
    }

    fn source_draws_replace_status_text(&self, surface: u32, rect: SurfaceRect) -> bool {
        self.source_draws_have_chapter_title(surface, rect)
    }

    fn source_draws_have_stale_bottom_status(&self, surface: u32, rect: SurfaceRect) -> bool {
        self.runtime.text_draws.iter().any(|draw| {
            draw.surface == surface
                && draw.origin_in_rect(rect)
                && self
                    .runtime
                    .frame_counter
                    .saturating_sub(draw.frame_counter)
                    > 12
                && Self::is_bottom_status_text_draw(draw)
        })
    }

    fn source_rect_has_low_pixel_variety(&self, surface: u32, rect: SurfaceRect) -> bool {
        let Some(surface) = self.runtime.surfaces.get(&surface) else {
            return false;
        };
        let bytes_per_pixel = bytes_per_pixel_for_bpp(surface.bpp);
        let width = rect.right.saturating_sub(rect.left);
        let height = rect.bottom.saturating_sub(rect.top);
        let total = width.saturating_mul(height);
        if total == 0 {
            return false;
        }
        let stride = total.saturating_add(4095) / 4096;
        let mut sampled = 0u32;
        let mut values = Vec::<u32>::new();
        let mut index = 0u32;
        for row in 0..height {
            let row_addr = surface
                .memory_va
                .saturating_add(rect.top.saturating_add(row).saturating_mul(surface.pitch))
                .saturating_add(rect.left.saturating_mul(bytes_per_pixel));
            let row_len = width.saturating_mul(bytes_per_pixel) as usize;
            let Ok(bytes) = self.image.read_bytes_va(row_addr, row_len) else {
                return false;
            };
            for pixel in 0..width as usize {
                if !index.is_multiple_of(stride) {
                    index = index.wrapping_add(1);
                    continue;
                }
                let offset = pixel.saturating_mul(bytes_per_pixel as usize);
                let value = Self::pixel_value(&bytes[offset..offset + bytes_per_pixel as usize]);
                if !values.contains(&value) {
                    values.push(value);
                    if values.len() > 2 {
                        return false;
                    }
                }
                sampled = sampled.saturating_add(1);
                index = index.wrapping_add(1);
            }
        }
        sampled >= 16 && values.len() <= 2
    }

    fn source_draws_have_chapter_title(&self, surface: u32, rect: SurfaceRect) -> bool {
        self.runtime
            .text_draws
            .iter()
            .filter(|draw| {
                draw.surface == surface
                    && draw.origin_in_rect(rect)
                    && draw.font_height >= 32
                    && draw.y >= 96
                    && draw.y < 320
            })
            .take(2)
            .count()
            >= 2
    }

    fn source_draws_have_dialogue_text(&self, surface: u32, rect: SurfaceRect) -> bool {
        self.runtime
            .text_draws
            .iter()
            .filter(|draw| {
                draw.surface == surface
                    && draw.origin_in_rect(rect)
                    && self
                        .runtime
                        .frame_counter
                        .saturating_sub(draw.frame_counter)
                        <= 12
                    && draw.font_height <= 24
                    && {
                        let bounds = draw.bounds();
                        bounds.left >= 96
                            && bounds.top >= 224
                            && bounds.top < 352
                            && bounds.right <= 560
                    }
            })
            .take(2)
            .count()
            >= 2
    }

    fn is_stale_bottom_status_draw_for_scene_copy(
        draw: &VirtualTextDraw,
        current_frame: u64,
        scene_replaces_status_text: bool,
    ) -> bool {
        if !scene_replaces_status_text || current_frame.saturating_sub(draw.frame_counter) <= 12 {
            return false;
        }
        Self::is_bottom_status_text_draw(draw)
    }

    fn is_bottom_status_text_draw(draw: &VirtualTextDraw) -> bool {
        let bounds = draw.bounds();
        bounds.left < 640 && bounds.top >= 352 && bounds.top < 480 && bounds.right > bounds.left
    }

    fn is_left_status_name_draw(draw: &VirtualTextDraw) -> bool {
        let bounds = draw.bounds();
        draw.font_height <= 24
            && bounds.left < 160
            && bounds.top >= 368
            && bounds.top < 416
            && bounds.right > bounds.left
            && !Self::text_draw_bytes_are_blank(&draw.bytes)
    }

    fn text_draw_bytes_are_blank(bytes: &[u8]) -> bool {
        bytes
            .iter()
            .all(|&byte| byte == 0 || byte == b' ' || byte == 0xA1)
    }

    fn scale_offset(offset: u32, dst_extent: u32, src_extent: u32) -> u32 {
        if src_extent == 0 {
            return 0;
        }
        ((offset as u64).saturating_mul(dst_extent as u64) / src_extent as u64) as u32
    }

    fn scale_extent(extent: u32, dst_extent: u32, src_extent: u32) -> u32 {
        if extent == 0 || src_extent == 0 {
            return extent;
        }
        let scaled = ((extent as u64)
            .saturating_mul(dst_extent as u64)
            .saturating_add(src_extent as u64 / 2)
            / src_extent as u64)
            .max(1);
        scaled.min(u32::MAX as u64) as u32
    }

    fn has_text_draws_intersecting(&self, surface: u32, rect: SurfaceRect) -> bool {
        self.runtime
            .text_draws
            .iter()
            .any(|draw| draw.surface == surface && draw.intersects_rect(rect))
    }

    fn remove_text_draws_in_rect(
        &mut self,
        surface: u32,
        rect: SurfaceRect,
        mode: TextRemovalMode,
    ) {
        self.runtime.text_draws.retain(|draw| {
            draw.surface != surface
                || match mode {
                    TextRemovalMode::CoveredOnly => !draw.covered_by_rect(rect),
                    TextRemovalMode::Intersecting => !draw.intersects_rect(rect),
                }
        });
    }

    fn shim_text_out_a(
        &mut self,
        args: &[u32],
        detail: &mut String,
        step: usize,
        eip: u32,
    ) -> Result<u32> {
        let hdc = args[0];
        let x = args[1] as i32;
        let y = args[2] as i32;
        let text_va = args[3];
        let count = args[4].min(4096) as usize;
        let text = if text_va != 0 && count != 0 {
            self.image.read_bytes_va(text_va, count)?
        } else {
            Vec::new()
        };
        let Some(dc) = self.runtime.dcs.get(&hdc).cloned() else {
            *detail = format!("ignored TextOutA for unknown DC 0x{hdc:08X}");
            return Ok(1);
        };
        let Some(surface) = dc.surface else {
            *detail = format!("ignored TextOutA for window DC 0x{hdc:08X}");
            return Ok(1);
        };
        let font = self.selected_font_for_dc(hdc);
        self.record_text_draw(surface, x, y, dc.text_color, font, text, Some((step, eip)));
        *detail = format!(
            "queued {} text bytes for surface 0x{surface:08X} at {x},{y} color=0x{:06X} font={}x{} weight={}",
            count,
            dc.text_color & 0x00ff_ffff,
            font.pixel_width(),
            font.pixel_height(),
            font.weight
        );
        Ok(1)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_text_draw(
        &mut self,
        surface: u32,
        x: i32,
        y: i32,
        colorref: u32,
        font: VirtualFont,
        bytes: Vec<u8>,
        trace_context: Option<(usize, u32)>,
    ) {
        let draw = VirtualTextDraw {
            frame_counter: self.runtime.frame_counter,
            surface,
            x,
            y,
            colorref,
            font_height: font.pixel_height(),
            font_width: font.pixel_width(),
            font_weight: font.weight,
            bytes,
        };
        if Self::is_left_status_name_draw(&draw) {
            self.runtime.last_left_status_text = Some(draw.clone());
        }
        if let Some((step, eip)) = trace_context {
            self.trace_text_draw(&draw, step, eip);
        }
        self.runtime.text_draws.push(draw);
        self.trim_transient_text_draws();
    }

    fn trim_transient_text_draws(&mut self) {
        const MAX_TRANSIENT_TEXT_DRAWS: usize = 128;
        const TEXT_DRAW_TRIM_THRESHOLD: usize = 512;

        if self.runtime.text_draws.len() <= TEXT_DRAW_TRIM_THRESHOLD {
            return;
        }

        // The 640x608 offscreen surface is the game's persistent GDI text atlas.
        // Only copied display overlays may be evicted before their pixels are overwritten.
        let display_height = self.runtime.display_height;
        let transient_count = self
            .runtime
            .text_draws
            .iter()
            .filter(|draw| {
                self.runtime
                    .surfaces
                    .get(&draw.surface)
                    .is_none_or(|surface| surface.height <= display_height)
            })
            .count();
        let mut remove_count = transient_count.saturating_sub(MAX_TRANSIENT_TEXT_DRAWS);
        if remove_count == 0 {
            return;
        }
        let surfaces = &self.runtime.surfaces;
        self.runtime.text_draws.retain(|draw| {
            let transient = surfaces
                .get(&draw.surface)
                .is_none_or(|surface| surface.height <= display_height);
            if remove_count != 0 && transient {
                remove_count -= 1;
                return false;
            }
            true
        });
    }

    fn trace_text_draw(&mut self, draw: &VirtualTextDraw, step: usize, eip: u32) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let bounds = draw.bounds();
        let mut state = BTreeMap::new();
        state.insert("x".to_string(), draw.x.to_string());
        state.insert("y".to_string(), draw.y.to_string());
        state.insert("bounds".to_string(), bounds.debug_label());
        state.insert("byte_len".to_string(), draw.bytes.len().to_string());
        self.trace_emit(RuntimeTraceEvent {
            event: "text-draw".to_string(),
            pc: Some(hex32(eip)),
            destination: Some(hex32(draw.surface)),
            rect: Some(bounds.debug_label()),
            text: Some(trace_text_preview(&draw.bytes)),
            font: Some(format!(
                "{}x{} weight={}",
                draw.font_width, draw.font_height, draw.font_weight
            )),
            color: Some(format!("0x{:06X}", draw.colorref & 0x00ff_ffff)),
            raw: Some(hex_bytes(&draw.bytes)),
            state,
            ..self.trace_event_base(step, eip)
        });
    }

    fn read_rect(&self, rect_va: u32, bounds: SurfaceRect) -> Result<SurfaceRect> {
        let left = self.image.read_u32_va(rect_va)? as i32;
        let top = self.image.read_u32_va(rect_va + 4)? as i32;
        let right = self.image.read_u32_va(rect_va + 8)? as i32;
        let bottom = self.image.read_u32_va(rect_va + 12)? as i32;
        Ok(SurfaceRect {
            left: (left.max(0) as u32).min(bounds.right),
            top: (top.max(0) as u32).min(bounds.bottom),
            right: (right.max(0) as u32).min(bounds.right),
            bottom: (bottom.max(0) as u32).min(bounds.bottom),
        }
        .normalized())
    }

    fn mark_surface_dirty(&mut self, object: u32, rect: SurfaceRect) {
        let mut advances_frame = false;
        if let Some(surface) = self.runtime.surfaces.get_mut(&object) {
            surface.mark_dirty(rect);
            advances_frame = surface.dirty_advances_frame(DDSCAPS_PRIMARYSURFACE);
        }
        if advances_frame {
            self.advance_frame(FRAME_ADVANCE_PRIMARY_DIRTY);
        }
    }

    fn mark_surface_dirty_by_memory(&mut self, memory_va: u32) {
        let mut advances_frame = false;
        let mut text_invalidation = None;
        for (&object, surface) in self.runtime.surfaces.iter_mut() {
            if surface.contains_memory_va(memory_va) {
                let bounds = surface.bounds();
                surface.mark_dirty(bounds);
                advances_frame = surface.dirty_advances_frame(DDSCAPS_PRIMARYSURFACE);
                text_invalidation = surface
                    .memory_write_rect(memory_va)
                    .map(|rect| (object, rect));
                break;
            }
        }
        if let Some((object, rect)) = text_invalidation {
            self.remove_text_draws_in_rect(object, rect, TextRemovalMode::Intersecting);
        }
        if advances_frame {
            self.advance_frame(FRAME_ADVANCE_MEMORY_DIRTY);
        }
    }

    fn advance_frame(&mut self, source: u8) {
        self.runtime.frame_counter = self.runtime.frame_counter.saturating_add(1);
        self.runtime.last_frame_advance_source = source;
    }

    fn pixel_value(bytes: &[u8]) -> u32 {
        let mut raw = [0u8; 4];
        let len = bytes.len().min(raw.len());
        raw[..len].copy_from_slice(&bytes[..len]);
        u32::from_le_bytes(raw)
    }

    fn write_system_palette_entries(&mut self, dst: u32, start: u32, count: u32) -> Result<()> {
        let palette = system_palette_entries();
        for index in 0..count.min(256) {
            let palette_index = start.saturating_add(index).min(255) as usize;
            let entry = palette[palette_index];
            let dst = dst.saturating_add(index.saturating_mul(4));
            self.image.write_u8_va(dst, entry.red)?;
            self.image.write_u8_va(dst + 1, entry.green)?;
            self.image.write_u8_va(dst + 2, entry.blue)?;
            self.image.write_u8_va(dst + 3, 0)?;
        }
        Ok(())
    }

    fn read_palette_entry(&self, va: u32) -> Result<PaletteEntry> {
        let bytes = self.image.read_bytes_va(va, 4)?;
        Ok(PaletteEntry {
            red: bytes[0],
            green: bytes[1],
            blue: bytes[2],
        })
    }

    fn load_palette_entries(
        &mut self,
        palette_object: u32,
        start: u32,
        count: u32,
        entries_va: u32,
    ) -> Result<()> {
        let start = start.min(255) as usize;
        let count = count.min(256 - start as u32) as usize;
        let mut entries = Vec::with_capacity(count);
        for index in 0..count {
            entries.push(self.read_palette_entry(entries_va + (index as u32) * 4)?);
        }
        let palette = self
            .runtime
            .palettes
            .entry(palette_object)
            .or_insert_with(|| VirtualPalette {
                entries: default_palette_entries(),
            });
        for (index, entry) in entries.into_iter().enumerate() {
            palette.entries[start + index] = entry;
        }
        Ok(())
    }

    fn capture_display_frame(&self) -> Result<Option<FrameSnapshot>> {
        let Some((_, surface)) = self.display_surface() else {
            return Ok(None);
        };
        if surface.width == 0 || surface.height == 0 {
            return Ok(None);
        }
        let (indexed, rgba) = self.surface_frame_pixels(surface)?;
        Ok(Some(FrameSnapshot {
            width: surface.width,
            height: surface.height,
            frame_counter: self.runtime.frame_counter,
            dirty: surface.dirty.map(FrameRect::from),
            indexed,
            rgba,
        }))
    }

    fn capture_text_overlay_snapshot(&self) -> TextOverlaySnapshot {
        self.capture_text_overlay_snapshot_for_frame(None)
    }

    fn capture_text_overlay_snapshot_for_frame(
        &self,
        frame: Option<&FrameSnapshot>,
    ) -> TextOverlaySnapshot {
        TextOverlaySnapshot {
            frame_counter: self.runtime.frame_counter,
            display_surface: self.display_surface().map(|(object, _)| object),
            display_palette_max_channel: self
                .display_palette_max_channel(frame.and_then(|frame| frame.indexed.as_deref())),
            surfaces: self
                .runtime
                .surfaces
                .iter()
                .map(|(&object, surface)| TextOverlaySurfaceSnapshot {
                    object,
                    width: surface.width,
                    height: surface.height,
                    dirty: surface.dirty.map(FrameRect::from),
                })
                .collect(),
            text_draws: self
                .runtime
                .text_draws
                .iter()
                .map(|draw| TextDrawSnapshot {
                    frame_counter: draw.frame_counter,
                    surface: draw.surface,
                    x: draw.x,
                    y: draw.y,
                    colorref: draw.colorref,
                    font_height: draw.font_height,
                    font_width: draw.font_width,
                    font_weight: draw.font_weight,
                    bytes: draw.bytes.clone(),
                })
                .collect(),
        }
    }

    fn display_palette_max_channel(&self, frame_indexed: Option<&[u8]>) -> Option<u8> {
        let (_, surface) = self.display_surface()?;
        if surface.bpp > 8 {
            return None;
        }
        let palette = surface.palette?;
        let palette = self.runtime.palettes.get(&palette)?;
        let owned_indexed;
        let indexed = if let Some(indexed) = frame_indexed {
            indexed
        } else {
            owned_indexed = self.surface_indexed_pixels(surface).ok()?;
            owned_indexed.as_slice()
        };
        let mut seen = [false; 256];
        let mut max_channel = 0u8;
        for &value in indexed {
            let index = value as usize;
            if seen[index] {
                continue;
            }
            seen[index] = true;
            let entry = effective_palette_entry(&palette.entries, index);
            max_channel = max_channel.max(entry.red).max(entry.green).max(entry.blue);
            if max_channel == u8::MAX {
                break;
            }
        }
        Some(max_channel)
    }

    fn capture_render_debug_snapshot(&self) -> Result<RenderDebugSnapshot> {
        let display_surface = self.display_surface().map(|(object, _)| object);
        let mut palettes = Vec::with_capacity(self.runtime.palettes.len());
        for (&object, palette) in &self.runtime.palettes {
            palettes.push(PaletteDebugSnapshot {
                object,
                entry_count: palette.entries.len(),
                nonzero_entries: palette
                    .entries
                    .iter()
                    .filter(|entry| entry.red != 0 || entry.green != 0 || entry.blue != 0)
                    .count(),
                hash: hash_palette_entries(&palette.entries),
                entries: palette
                    .entries
                    .iter()
                    .map(|entry| [entry.red, entry.green, entry.blue])
                    .collect(),
                first_entries: palette
                    .entries
                    .iter()
                    .take(16)
                    .map(|entry| [entry.red, entry.green, entry.blue])
                    .collect(),
            });
        }

        let mut surfaces = Vec::with_capacity(self.runtime.surfaces.len());
        for (&object, surface) in &self.runtime.surfaces {
            let full_memory = self
                .image
                .read_bytes_va(surface.memory_va, surface.pixel_len()?)?;
            let (visible_indexed_hash, visible_indexed_unique, visible_indexed_top) =
                if surface.bpp <= 8 {
                    let indexed = self.surface_indexed_pixels(surface)?;
                    let (unique, top) = Self::indexed_stats(&indexed);
                    (Some(hash_bytes_hex(&indexed)), Some(unique), top)
                } else {
                    (None, None, Vec::new())
                };
            let palette_entries = surface.palette.and_then(|palette| {
                self.runtime
                    .palettes
                    .get(&palette)
                    .map(|palette| palette.entries.as_slice())
            });
            let palette_hash = palette_entries.map(hash_palette_entries);
            let visible_palette_nonzero_indices = palette_entries.map(|entries| {
                visible_indexed_top
                    .iter()
                    .filter(|item| {
                        let entry = effective_palette_entry(entries, item.value as usize);
                        entry.red != 0 || entry.green != 0 || entry.blue != 0
                    })
                    .count()
            });
            let visible_palette_top_entries = palette_entries
                .map(|entries| {
                    visible_indexed_top
                        .iter()
                        .map(|item| {
                            let entry = effective_palette_entry(entries, item.value as usize);
                            IndexedPaletteEntry {
                                value: item.value,
                                red: entry.red,
                                green: entry.green,
                                blue: entry.blue,
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();

            surfaces.push(SurfaceDebugSnapshot {
                object,
                width: surface.width,
                height: surface.height,
                bpp: surface.bpp,
                pitch: surface.pitch,
                expected_row_bytes: surface
                    .width
                    .saturating_mul(bytes_per_pixel_for_bpp(surface.bpp)),
                caps: surface.caps,
                is_primary: surface.caps & DDSCAPS_PRIMARYSURFACE != 0,
                is_backbuffer: surface.caps & DDSCAPS_BACKBUFFER != 0,
                memory_va: surface.memory_va,
                desc_flags: surface.desc_flags,
                palette: surface.palette,
                palette_hash,
                visible_indexed_hash,
                visible_indexed_unique,
                visible_indexed_top,
                visible_palette_top_entries,
                visible_palette_nonzero_indices,
                full_memory_hash: hash_bytes_hex(&full_memory),
                dirty: surface.dirty.map(FrameRect::from),
                attached_surface: surface.attached_surface,
                source_color_key: surface.source_color_key.map(|key| SurfaceColorKeySnapshot {
                    low: key.low,
                    high: key.high,
                }),
            });
        }

        let recent_api_calls = self.recent_debug_api_calls();

        let mut recent_audio_api_calls = self
            .runtime
            .audio_api_calls
            .iter()
            .rev()
            .take(RECENT_AUDIO_API_CALL_DEBUG_LIMIT)
            .cloned()
            .collect::<Vec<_>>();
        recent_audio_api_calls.reverse();

        Ok(RenderDebugSnapshot {
            frame_counter: self.runtime.frame_counter,
            display_surface,
            surfaces,
            palettes,
            text_draws: self
                .runtime
                .text_draws
                .iter()
                .map(|draw| TextDrawSnapshot {
                    frame_counter: draw.frame_counter,
                    surface: draw.surface,
                    x: draw.x,
                    y: draw.y,
                    colorref: draw.colorref,
                    font_height: draw.font_height,
                    font_width: draw.font_width,
                    font_weight: draw.font_weight,
                    bytes: draw.bytes.clone(),
                })
                .collect(),
            api_call_count: self.runtime.api_calls.len(),
            recent_api_calls,
            recent_audio_api_calls,
        })
    }

    fn display_surface(&self) -> Option<(u32, &VirtualSurface)> {
        self.runtime
            .surfaces
            .iter()
            .find(|(_, surface)| surface.caps & DDSCAPS_PRIMARYSURFACE != 0)
            .or_else(|| self.runtime.surfaces.iter().next())
            .map(|(&object, surface)| (object, surface))
    }

    fn recent_debug_api_calls(&self) -> Vec<ApiCallEvent> {
        let mut calls = self
            .runtime
            .api_calls
            .iter()
            .rev()
            .filter(|call| !Self::is_debug_polling_api_call(call))
            .take(RECENT_API_CALL_DEBUG_LIMIT)
            .cloned()
            .collect::<Vec<_>>();
        if calls.is_empty() {
            calls = self
                .runtime
                .api_calls
                .iter()
                .rev()
                .take(RECENT_API_CALL_DEBUG_LIMIT)
                .cloned()
                .collect();
        }
        calls.reverse();
        calls
    }

    fn is_debug_polling_api_call(call: &ApiCallEvent) -> bool {
        (call.dll == "KERNEL32.dll" && call.name == "GetTickCount")
            || (call.dll == "USER32.dll"
                && call.name == "PeekMessageA"
                && call.detail == "empty message queue")
    }

    fn surface_indexed_pixels(&self, surface: &VirtualSurface) -> Result<Vec<u8>> {
        let mut indexed = Vec::with_capacity(surface.width.saturating_mul(surface.height) as usize);
        for y in 0..surface.height {
            let row_va = surface.memory_va + y.saturating_mul(surface.pitch);
            let row = self.image.read_slice_va(row_va, surface.pitch as usize)?;
            indexed.extend(row.iter().copied().take(surface.width as usize));
        }
        Ok(indexed)
    }

    fn surface_frame_pixels(&self, surface: &VirtualSurface) -> Result<(Option<Vec<u8>>, Vec<u8>)> {
        let pixel_count = surface.width.saturating_mul(surface.height) as usize;
        let mut rgba = vec![0; pixel_count.saturating_mul(4)];
        let width = surface.width as usize;
        let bytes_per_pixel = bytes_per_pixel_for_bpp(surface.bpp) as usize;
        if surface.bpp <= 8 {
            let mut indexed = vec![0; pixel_count];
            let palette = surface
                .palette
                .and_then(|palette_object| self.runtime.palettes.get(&palette_object))
                .map(|palette| palette.entries.as_slice());
            let lookup = palette_rgba_lookup(palette);
            for y in 0..surface.height {
                let row_va = surface.memory_va + y.saturating_mul(surface.pitch);
                let row = self.image.read_slice_va(row_va, surface.pitch as usize)?;
                let row_start = y as usize * width;
                let copy_len = row.len().min(width);
                indexed[row_start..row_start + copy_len].copy_from_slice(&row[..copy_len]);
                for x in 0..width {
                    let index = row.get(x).copied().unwrap_or(0) as usize;
                    let dst = (row_start + x) * 4;
                    rgba[dst..dst + 4].copy_from_slice(&lookup[index]);
                }
            }
            return Ok((Some(indexed), rgba));
        }

        for y in 0..surface.height {
            let row_va = surface.memory_va + y.saturating_mul(surface.pitch);
            let row = self.image.read_slice_va(row_va, surface.pitch as usize)?;
            let row_start = y as usize * width;
            for x in 0..width {
                let dst = (row_start + x) * 4;
                if bytes_per_pixel >= 3 {
                    let src = x.saturating_mul(bytes_per_pixel);
                    rgba[dst] = row.get(src + 2).copied().unwrap_or(0);
                    rgba[dst + 1] = row.get(src + 1).copied().unwrap_or(0);
                    rgba[dst + 2] = row.get(src).copied().unwrap_or(0);
                }
                rgba[dst + 3] = 255;
            }
        }
        Ok((None, rgba))
    }

    fn indexed_stats(indexed: &[u8]) -> (usize, Vec<IndexedValueCount>) {
        let mut counts = [0usize; 256];
        for &value in indexed {
            counts[value as usize] = counts[value as usize].saturating_add(1);
        }
        let unique = counts.iter().filter(|&&count| count != 0).count();
        let mut top = counts
            .iter()
            .enumerate()
            .filter(|&(_, &count)| count != 0)
            .map(|(value, &count)| IndexedValueCount {
                value: value as u8,
                count,
            })
            .collect::<Vec<_>>();
        top.sort_by(|left, right| {
            right
                .count
                .cmp(&left.count)
                .then_with(|| left.value.cmp(&right.value))
        });
        top.truncate(16);
        (unique, top)
    }

    fn create_direct_draw_palette_object(&mut self) -> Result<u32> {
        let (object, vtable) = self.create_com_object(ComObjectKind::DirectDrawPalette, 0x28)?;
        self.write_iunknown_methods(vtable, "IDirectDrawPalette")?;
        self.write_com_method(
            vtable,
            0x18,
            "IDirectDrawPalette",
            "SetEntries",
            5,
            ComAction::PaletteSetEntries,
        )?;
        self.write_com_method(
            vtable,
            0x20,
            "IDirectDrawPalette",
            "SetEntries",
            3,
            ComAction::PaletteSetEntries,
        )?;
        self.runtime.palettes.insert(
            object,
            VirtualPalette {
                entries: default_palette_entries(),
            },
        );
        Ok(object)
    }

    fn ensure_command_line(&mut self) -> Result<u32> {
        if let Some(ptr) = self.runtime.command_line_va {
            return Ok(ptr);
        }
        let ptr = self.alloc_scratch(64, 4)?;
        self.image
            .write_bytes_va(ptr, b"\"C:\\RUNTIME\\program.exe\"\0")?;
        self.runtime.command_line_va = Some(ptr);
        Ok(ptr)
    }

    fn write_zeroes(&mut self, va: u32, size: usize) -> Result<()> {
        self.image.write_bytes_va(va, &vec![0; size])
    }

    fn read_logfont(&self, va: u32) -> Result<VirtualFont> {
        if va == 0 {
            return Ok(VirtualFont::default_text());
        }
        let height = self.image.read_u32_va(va)? as i32;
        let width = self.image.read_u32_va(va + 4)? as i32;
        let weight = self.image.read_u32_va(va + 16).unwrap_or(400);
        Ok(VirtualFont {
            height,
            width,
            weight,
        })
    }

    fn selected_font_for_dc(&self, hdc: u32) -> VirtualFont {
        self.runtime
            .dcs
            .get(&hdc)
            .and_then(|dc| dc.font)
            .and_then(|handle| self.runtime.fonts.get(&handle).copied())
            .unwrap_or_else(VirtualFont::default_text)
    }

    fn write_c_string_limited(&mut self, va: u32, capacity: usize, value: &str) -> Result<u32> {
        if capacity == 0 {
            return Ok(0);
        }
        let bytes = value.as_bytes();
        let copy_len = bytes.len().min(capacity.saturating_sub(1));
        self.image.write_bytes_va(va, &bytes[..copy_len])?;
        self.image.write_u8_va(va + copy_len as u32, 0)?;
        Ok(copy_len as u32)
    }

    fn write_system_time(&mut self, va: u32) -> Result<()> {
        self.write_system_time_fields(va, self.virtual_system_time())
    }

    fn write_local_time(&mut self, va: u32) -> Result<()> {
        self.write_system_time_fields(va, self.virtual_local_time())
    }

    fn write_system_time_fields(&mut self, va: u32, fields: [u16; 8]) -> Result<()> {
        if va == 0 {
            return Ok(());
        }
        for (index, field) in fields.iter().copied().enumerate() {
            self.image
                .write_bytes_va(va + (index as u32) * 2, &field.to_le_bytes())?;
        }
        Ok(())
    }

    fn virtual_system_time(&self) -> [u16; 8] {
        Self::system_time_from_file_time(self.virtual_utc_file_time())
    }

    fn virtual_local_time(&self) -> [u16; 8] {
        Self::system_time_from_file_time(Self::local_file_time_from_utc_file_time(
            self.virtual_utc_file_time(),
        ))
    }

    fn read_file_time(&self, va: u32) -> Result<u64> {
        if va == 0 {
            return Ok(0);
        }
        let low = self.image.read_u32_va(va)? as u64;
        let high = self.image.read_u32_va(va + 4)? as u64;
        Ok(low | (high << 32))
    }

    fn write_file_time(&mut self, va: u32, file_time: u64) -> Result<()> {
        if va == 0 {
            return Ok(());
        }
        self.image.write_u32_va(va, file_time as u32)?;
        self.image.write_u32_va(va + 4, (file_time >> 32) as u32)
    }

    fn fixed_virtual_system_time() -> [u16; 8] {
        [2026, 7, 6, 4, 12, 0, 0, 0]
    }

    fn fixed_virtual_file_time() -> u64 {
        Self::file_time_from_system_time(Self::fixed_virtual_system_time())
    }

    fn virtual_utc_file_time(&self) -> u64 {
        self.runtime
            .wall_clock_epoch_millis
            .map(Self::file_time_from_unix_millis)
            .unwrap_or_else(|| {
                Self::fixed_virtual_file_time()
                    .saturating_add(self.runtime.time_seed_millis as u64 * 10_000)
            })
    }

    fn file_time_from_unix_millis(epoch_millis: u64) -> u64 {
        epoch_millis
            .saturating_add(WINDOWS_UNIX_EPOCH_MILLIS)
            .saturating_mul(10_000)
    }

    fn local_file_time_from_utc_file_time(file_time: u64) -> u64 {
        file_time.saturating_add(KST_OFFSET_MILLIS.saturating_mul(10_000))
    }

    fn file_time_from_system_time(fields: [u16; 8]) -> u64 {
        let days = Self::days_from_civil(fields[0] as i32, fields[1] as u32, fields[3] as u32);
        let seconds = days
            .saturating_mul(86_400)
            .saturating_add(fields[4] as i64 * 3_600)
            .saturating_add(fields[5] as i64 * 60)
            .saturating_add(fields[6] as i64);
        let windows_seconds = seconds.saturating_add(11_644_473_600);
        (windows_seconds as u64)
            .saturating_mul(10_000_000)
            .saturating_add(fields[7] as u64 * 10_000)
    }

    fn system_time_from_file_time(file_time: u64) -> [u16; 8] {
        let total_millis = file_time / 10_000;
        let windows_seconds = (total_millis / 1000) as i64;
        let unix_seconds = windows_seconds.saturating_sub(11_644_473_600);
        let days = unix_seconds.div_euclid(86_400);
        let second_of_day = unix_seconds.rem_euclid(86_400);
        let (year, month, day) = Self::civil_from_days(days);
        [
            year as u16,
            month as u16,
            Self::day_of_week(days) as u16,
            day as u16,
            (second_of_day / 3_600) as u16,
            ((second_of_day % 3_600) / 60) as u16,
            (second_of_day % 60) as u16,
            (total_millis % 1000) as u16,
        ]
    }

    fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
        let mut y = year as i64;
        let m = month as i64;
        let d = day as i64;
        y -= i64::from(m <= 2);
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let mp = m + if m > 2 { -3 } else { 9 };
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    fn civil_from_days(days: i64) -> (i32, u32, u32) {
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let mut y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = mp + if mp < 10 { 3 } else { -9 };
        y += i64::from(m <= 2);
        (y as i32, m as u32, d as u32)
    }

    fn day_of_week(days_since_unix_epoch: i64) -> u32 {
        (days_since_unix_epoch + 4).rem_euclid(7) as u32
    }

    fn read_optional_string(&self, va: u32) -> Result<String> {
        if va == 0 {
            Ok(String::new())
        } else {
            self.image.read_c_string_va(va, 1024)
        }
    }

    fn read_c_bytes(&self, va: u32, max_len: usize) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        if va == 0 {
            return Ok(bytes);
        }
        for offset in 0..max_len {
            let value = self.image.read_u8_va(va + offset as u32)?;
            if value == 0 {
                return Ok(bytes);
            }
            bytes.push(value);
        }
        Err(PeError::Format(format!(
            "unterminated byte string at 0x{va:08X}"
        )))
    }

    fn shim_wsprintf_a(&mut self, args: &[u32], detail: &mut String) -> Result<u32> {
        let dst = args[0];
        let format_va = args[1];
        let format = self.read_c_bytes(format_va, 4096)?;
        let mut output = Vec::new();
        let mut fmt_index = 0usize;
        let mut var_index = 0usize;

        while fmt_index < format.len() && output.len() < 4095 {
            let byte = format[fmt_index];
            if byte != b'%' {
                output.push(byte);
                fmt_index += 1;
                continue;
            }

            fmt_index += 1;
            if fmt_index >= format.len() {
                output.push(b'%');
                break;
            }
            if format[fmt_index] == b'%' {
                output.push(b'%');
                fmt_index += 1;
                continue;
            }

            let mut zero_pad = false;
            if format[fmt_index] == b'0' {
                zero_pad = true;
                fmt_index += 1;
            }

            let mut width = 0usize;
            while fmt_index < format.len() && format[fmt_index].is_ascii_digit() {
                width = width
                    .saturating_mul(10)
                    .saturating_add((format[fmt_index] - b'0') as usize);
                fmt_index += 1;
            }

            while fmt_index < format.len() && matches!(format[fmt_index], b'h' | b'l' | b'L') {
                fmt_index += 1;
            }
            if fmt_index >= format.len() {
                break;
            }

            let spec = format[fmt_index];
            fmt_index += 1;
            let arg = self.stack_arg(2 + var_index)?;
            var_index += 1;

            match spec {
                b'd' | b'i' => {
                    let value = arg as i32;
                    Self::append_padded_ascii(&mut output, &value.to_string(), width, zero_pad);
                }
                b'u' => {
                    Self::append_padded_ascii(&mut output, &arg.to_string(), width, zero_pad);
                }
                b'x' => {
                    Self::append_padded_ascii(&mut output, &format!("{arg:x}"), width, zero_pad);
                }
                b'X' => {
                    Self::append_padded_ascii(&mut output, &format!("{arg:X}"), width, zero_pad);
                }
                b'c' => output.push((arg & 0xff) as u8),
                b's' => output.extend(self.read_c_bytes(arg, 1024)?),
                _ => {
                    output.push(b'%');
                    output.push(spec);
                }
            }
        }

        output.truncate(4095);
        self.image.write_bytes_va(dst, &output)?;
        self.image.write_u8_va(dst + output.len() as u32, 0)?;
        *detail = format!("formatted {} bytes from 0x{format_va:08X}", output.len());
        Ok(output.len() as u32)
    }

    fn append_padded_ascii(output: &mut Vec<u8>, value: &str, width: usize, zero_pad: bool) {
        let pad = width.saturating_sub(value.len());
        let pad_byte = if zero_pad { b'0' } else { b' ' };
        output.extend(std::iter::repeat_n(pad_byte, pad));
        output.extend(value.as_bytes());
    }

    fn read_proc_name(&self, value: u32) -> Result<String> {
        if value <= 0xffff {
            Ok(format!("ordinal_{value}"))
        } else {
            self.read_optional_string(value)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_file_api_event(
        &mut self,
        name: &str,
        args: &[u32],
        result: u32,
        step: usize,
        eip: u32,
        path: Option<&str>,
        address: Option<u32>,
        byte_length: Option<usize>,
        data: Option<&[u8]>,
        detail: String,
        mut state: BTreeMap<String, String>,
    ) {
        if !self.runtime.tracer.enabled {
            return;
        }
        let canonical = path.map(canonical_virtual_file_path);
        let save_slot = canonical.as_deref().and_then(save_slot_number_from_path);
        if let Some(path) = path {
            state.insert("path".to_string(), path.to_string());
        }
        if let Some(canonical) = canonical.as_deref() {
            state.insert("canonical_path".to_string(), canonical.to_string());
        }
        if let Some(slot) = save_slot {
            state.insert("save_slot".to_string(), slot.to_string());
        }
        if let Some(bytes) = data {
            state.insert("data_hash".to_string(), hash_bytes_hex(bytes));
            let preview_len = bytes.len().min(64);
            state.insert("raw_preview_len".to_string(), preview_len.to_string());
        }
        let raw = data.map(|bytes| {
            let preview_len = bytes.len().min(64);
            hex_bytes(&bytes[..preview_len])
        });
        let caller = self.image.read_u32_va(self.cpu.esp).ok().map(hex32);
        self.trace_emit(RuntimeTraceEvent {
            event: if save_slot.is_some() {
                "save-file-api"
            } else {
                "file-api"
            }
            .to_string(),
            pc: Some(hex32(eip)),
            caller,
            dll: Some("KERNEL32".to_string()),
            name: Some(name.to_string()),
            args: args.iter().copied().map(hex32).collect(),
            result: Some(hex32(result)),
            address: address.map(hex32),
            byte_length,
            raw,
            trigger: save_slot.map(|slot| format!("save-slot-{slot}")),
            detail: Some(detail),
            state,
            ..self.trace_event_base(step, eip)
        });
    }

    fn shim_create_file(
        &mut self,
        args: &[u32],
        detail: &mut String,
        step: usize,
        eip: u32,
    ) -> Result<u32> {
        let requested = self.read_optional_string(args[0])?;
        let access = args[1];
        let creation = args[4];
        let writable = access & GENERIC_WRITE != 0;
        let canonical = canonical_virtual_file_path(&requested);
        let (display, data) = if writable {
            let existing = self
                .runtime
                .virtual_files
                .get(&canonical)
                .cloned()
                .or_else(|| {
                    self.resolve_asset_data(&requested)
                        .ok()
                        .flatten()
                        .map(|(_, data)| data)
                });
            match creation {
                CREATE_ALWAYS => (format!("virtual:{canonical}"), Vec::new()),
                CREATE_NEW if existing.is_none() => (format!("virtual:{canonical}"), Vec::new()),
                OPEN_ALWAYS => (
                    format!("virtual:{canonical}"),
                    existing.unwrap_or_else(Vec::new),
                ),
                TRUNCATE_EXISTING if existing.is_some() => {
                    (format!("virtual:{canonical}"), Vec::new())
                }
                OPEN_EXISTING | TRUNCATE_EXISTING if existing.is_some() => {
                    (format!("virtual:{canonical}"), existing.unwrap_or_default())
                }
                _ => {
                    *detail = format!(
                        "file open failed: {requested} access=0x{access:08X} creation={creation}"
                    );
                    let mut state = BTreeMap::new();
                    state.insert("requested_path".to_string(), requested.clone());
                    state.insert("canonical_path".to_string(), canonical.clone());
                    state.insert("access".to_string(), hex32(access));
                    state.insert("creation".to_string(), creation.to_string());
                    state.insert("writable".to_string(), writable.to_string());
                    self.trace_file_api_event(
                        "CreateFileA",
                        args,
                        0xffff_ffff,
                        step,
                        eip,
                        Some(&requested),
                        None,
                        None,
                        None,
                        detail.clone(),
                        state,
                    );
                    return Ok(0xffff_ffff);
                }
            }
        } else if let Some(data) = self.runtime.virtual_files.get(&canonical).cloned() {
            (format!("virtual:{canonical}"), data)
        } else {
            let Some((display, data)) = self.resolve_asset_data(&requested)? else {
                *detail = format!("file open failed: {requested}");
                let mut state = BTreeMap::new();
                state.insert("requested_path".to_string(), requested.clone());
                state.insert("canonical_path".to_string(), canonical.clone());
                state.insert("access".to_string(), hex32(access));
                state.insert("creation".to_string(), creation.to_string());
                state.insert("writable".to_string(), writable.to_string());
                self.trace_file_api_event(
                    "CreateFileA",
                    args,
                    0xffff_ffff,
                    step,
                    eip,
                    Some(&requested),
                    None,
                    None,
                    None,
                    detail.clone(),
                    state,
                );
                return Ok(0xffff_ffff);
            };
            (display, data)
        };
        let handle = self.next_handle();
        let initial_data = data.clone();
        self.runtime
            .files
            .insert(handle, VirtualFile::new(display.clone(), data, writable));
        if writable {
            self.runtime
                .virtual_files
                .insert(canonical.clone(), initial_data.clone());
            *detail = format!(
                "file open/write candidate: {requested} => {display} access=0x{access:08X} creation={creation}"
            );
        } else {
            *detail = format!("file open/read candidate: {requested} => {display}");
        }
        let mut state = BTreeMap::new();
        state.insert("handle".to_string(), hex32(handle));
        state.insert("requested_path".to_string(), requested.clone());
        state.insert("display_path".to_string(), display.clone());
        state.insert("canonical_path".to_string(), canonical);
        state.insert("access".to_string(), hex32(access));
        state.insert("creation".to_string(), creation.to_string());
        state.insert("writable".to_string(), writable.to_string());
        state.insert("size".to_string(), initial_data.len().to_string());
        self.trace_file_api_event(
            "CreateFileA",
            args,
            handle,
            step,
            eip,
            Some(&display),
            None,
            Some(initial_data.len()),
            Some(&initial_data),
            detail.clone(),
            state,
        );
        Ok(handle)
    }

    fn resolve_asset_data(&self, requested: &str) -> Result<Option<(String, Vec<u8>)>> {
        if let Some((name, data)) = self.image.memory_asset_bytes(requested) {
            return Ok(Some((format!("memory:{name}"), data)));
        }
        let Some(path) = self.resolve_asset_path(requested) else {
            return Ok(None);
        };
        let data = fs::read(&path)?;
        Ok(Some((normalize_path(&path), data)))
    }

    fn shim_read_file(
        &mut self,
        args: &[u32],
        detail: &mut String,
        step: usize,
        eip: u32,
    ) -> Result<u32> {
        let handle = args[0];
        let buffer = args[1];
        let requested = args[2] as usize;
        let bytes_read_ptr = args[3];
        let resource_info = self.runtime.resource_handles.get(&handle).cloned();
        let Some((chunk, cursor_before, cursor_after, file_path)) = ({
            if let Some(file) = self.runtime.files.get_mut(&handle) {
                let cursor_before = file.cursor;
                let chunk = file.read_chunk(requested);
                let cursor_after = file.cursor;
                let file_path = file.path.clone();
                Some((chunk, cursor_before, cursor_after, file_path))
            } else {
                None
            }
        }) else {
            *detail = format!("read failed: unknown handle 0x{handle:08X}");
            if bytes_read_ptr != 0 {
                self.image.write_u32_va(bytes_read_ptr, 0)?;
            }
            let mut state = BTreeMap::new();
            state.insert("handle".to_string(), hex32(handle));
            state.insert("buffer".to_string(), hex32(buffer));
            state.insert("requested".to_string(), requested.to_string());
            state.insert("bytes_read_ptr".to_string(), hex32(bytes_read_ptr));
            self.trace_file_api_event(
                "ReadFile",
                args,
                0,
                step,
                eip,
                None,
                Some(buffer),
                Some(0),
                None,
                detail.clone(),
                state,
            );
            return Ok(0);
        };
        let count = chunk.len();
        self.image.write_bytes_va(buffer, &chunk)?;
        if let Some(resource) = &resource_info {
            let range = ResourceMemoryRange {
                start: buffer,
                end: buffer.saturating_add(count as u32),
                resource_name: resource.resource_name.clone(),
                resource_type: resource.resource_type.clone(),
                archive_path: Some(resource.archive_path.clone()),
                archive_offset: Some(resource.archive_offset),
                archive_size: Some(resource.archive_size),
                source_start: Some(cursor_before.min(u32::MAX as usize) as u32),
                source_end: Some(cursor_after.min(u32::MAX as usize) as u32),
                pixel_hash: Some(hash_bytes_hex(&chunk)),
            };
            self.remember_resource_memory_range(range.clone());
            self.trace_resource_memory_event(
                "resource-read",
                &range,
                0,
                self.cpu.eip,
                None,
                format!(
                    "file read mapped {} bytes from {} into 0x{buffer:08X}",
                    count, resource.resource_name
                ),
            );
        }
        if bytes_read_ptr != 0 {
            self.image.write_u32_va(bytes_read_ptr, count as u32)?;
        }
        *detail = format!(
            "file read: {} bytes from {} at cursor {}",
            count, file_path, cursor_after
        );
        let mut state = BTreeMap::new();
        state.insert("handle".to_string(), hex32(handle));
        state.insert("buffer".to_string(), hex32(buffer));
        state.insert("requested".to_string(), requested.to_string());
        state.insert("bytes_read_ptr".to_string(), hex32(bytes_read_ptr));
        state.insert("cursor_before".to_string(), cursor_before.to_string());
        state.insert("cursor_after".to_string(), cursor_after.to_string());
        state.insert("bytes_read".to_string(), count.to_string());
        state.insert(
            "is_resource_handle".to_string(),
            resource_info.is_some().to_string(),
        );
        self.trace_file_api_event(
            "ReadFile",
            args,
            1,
            step,
            eip,
            Some(&file_path),
            Some(buffer),
            Some(count),
            Some(&chunk),
            detail.clone(),
            state,
        );
        Ok(1)
    }

    fn shim_write_file(
        &mut self,
        args: &[u32],
        detail: &mut String,
        step: usize,
        eip: u32,
    ) -> Result<u32> {
        let handle = args[0];
        let buffer = args[1];
        let requested = args[2];
        let Some(file) = self.runtime.files.get_mut(&handle) else {
            *detail = format!("write failed: unknown handle 0x{handle:08X}");
            if args[3] != 0 {
                self.image.write_u32_va(args[3], 0)?;
            }
            let mut state = BTreeMap::new();
            state.insert("handle".to_string(), hex32(handle));
            state.insert("buffer".to_string(), hex32(buffer));
            state.insert("requested".to_string(), requested.to_string());
            state.insert("bytes_written_ptr".to_string(), hex32(args[3]));
            self.trace_file_api_event(
                "WriteFile",
                args,
                0,
                step,
                eip,
                None,
                Some(buffer),
                Some(0),
                None,
                detail.clone(),
                state,
            );
            return Ok(0);
        };
        let bytes = self.image.read_bytes_va(buffer, requested as usize)?;
        let path = file.path.clone();
        let cursor_before = file.cursor;
        let writable = file.writable;
        let written = file.write_chunk(&bytes);
        if file.writable {
            let canonical = canonical_virtual_file_path(&file.path);
            self.runtime
                .virtual_files
                .insert(canonical, file.data.clone());
        }
        if args[3] != 0 {
            self.image.write_u32_va(args[3], written as u32)?;
        }
        *detail = format!(
            "file write: {} bytes to {} at cursor {}",
            written, path, file.cursor
        );
        let mut state = BTreeMap::new();
        state.insert("handle".to_string(), hex32(handle));
        state.insert("buffer".to_string(), hex32(buffer));
        state.insert("requested".to_string(), requested.to_string());
        state.insert("bytes_written_ptr".to_string(), hex32(args[3]));
        state.insert("cursor_before".to_string(), cursor_before.to_string());
        state.insert("cursor_after".to_string(), file.cursor.to_string());
        state.insert("bytes_written".to_string(), written.to_string());
        state.insert("writable".to_string(), writable.to_string());
        self.trace_file_api_event(
            "WriteFile",
            args,
            1,
            step,
            eip,
            Some(&path),
            Some(buffer),
            Some(written),
            Some(&bytes[..written.min(bytes.len())]),
            detail.clone(),
            state,
        );
        Ok(1)
    }

    fn shim_close_handle(
        &mut self,
        args: &[u32],
        detail: &mut String,
        step: usize,
        eip: u32,
    ) -> Result<u32> {
        let handle = args[0];
        let file = self.runtime.files.remove(&handle);
        if let Some(file) = file {
            let completed_save_write =
                file.writable && save_slot_number_from_path(&file.path).is_some();
            *detail = format!(
                "file close: {} cursor {} size {}",
                file.path,
                file.cursor,
                file.data.len()
            );
            let mut state = BTreeMap::new();
            state.insert("handle".to_string(), hex32(handle));
            state.insert("cursor".to_string(), file.cursor.to_string());
            state.insert("size".to_string(), file.data.len().to_string());
            state.insert("writable".to_string(), file.writable.to_string());
            self.trace_file_api_event(
                "CloseHandle",
                args,
                1,
                step,
                eip,
                Some(&file.path),
                None,
                Some(file.data.len()),
                None,
                detail.clone(),
                state,
            );
            if completed_save_write {
                self.runtime.save_revision = self.runtime.save_revision.wrapping_add(1);
            }
        } else {
            *detail = format!("close non-file handle 0x{handle:08X}");
            let mut state = BTreeMap::new();
            state.insert("handle".to_string(), hex32(handle));
            self.trace_file_api_event(
                "CloseHandle",
                args,
                1,
                step,
                eip,
                None,
                None,
                None,
                None,
                detail.clone(),
                state,
            );
        }
        Ok(1)
    }

    fn shim_get_file_size(
        &mut self,
        args: &[u32],
        detail: &mut String,
        step: usize,
        eip: u32,
    ) -> Result<u32> {
        let handle = args[0];
        let high = args[1];
        if high != 0 {
            self.image.write_u32_va(high, 0)?;
        }
        let result = if let Some(file) = self.runtime.files.get(&handle) {
            *detail = format!("file size: {}", file.path);
            file.size_u32()
        } else {
            *detail = format!("unknown file handle 0x{handle:08X}");
            0xffff_ffff
        };
        let mut state = BTreeMap::new();
        state.insert("handle".to_string(), hex32(handle));
        state.insert("high_ptr".to_string(), hex32(high));
        let file_snapshot = self.runtime.files.get(&handle).map(|file| {
            (
                file.path.clone(),
                file.data.len(),
                file.cursor,
                file.writable,
            )
        });
        if let Some((path, size, cursor, writable)) = file_snapshot {
            state.insert("size".to_string(), size.to_string());
            state.insert("cursor".to_string(), cursor.to_string());
            state.insert("writable".to_string(), writable.to_string());
            self.trace_file_api_event(
                "GetFileSize",
                args,
                result,
                step,
                eip,
                Some(&path),
                None,
                Some(size),
                None,
                detail.clone(),
                state,
            );
        } else {
            self.trace_file_api_event(
                "GetFileSize",
                args,
                result,
                step,
                eip,
                None,
                None,
                None,
                None,
                detail.clone(),
                state,
            );
        }
        Ok(result)
    }

    fn shim_set_file_pointer(
        &mut self,
        args: &[u32],
        detail: &mut String,
        step: usize,
        eip: u32,
    ) -> Result<u32> {
        let handle = args[0];
        let distance = args[1] as i32;
        let method = args[3];
        let Some(file) = self.runtime.files.get_mut(&handle) else {
            *detail = format!("seek failed: unknown handle 0x{handle:08X}");
            let mut state = BTreeMap::new();
            state.insert("handle".to_string(), hex32(handle));
            state.insert("distance".to_string(), distance.to_string());
            state.insert("method".to_string(), method.to_string());
            self.trace_file_api_event(
                "SetFilePointer",
                args,
                0xffff_ffff,
                step,
                eip,
                None,
                None,
                None,
                None,
                detail.clone(),
                state,
            );
            return Ok(0xffff_ffff);
        };
        let path = file.path.clone();
        let cursor_before = file.cursor;
        let cursor = file.seek(distance, method);
        *detail = format!("file seek: {} cursor {}", file.path, file.cursor);
        let mut state = BTreeMap::new();
        state.insert("handle".to_string(), hex32(handle));
        state.insert("distance".to_string(), distance.to_string());
        state.insert("method".to_string(), method.to_string());
        state.insert("cursor_before".to_string(), cursor_before.to_string());
        state.insert("cursor_after".to_string(), file.cursor.to_string());
        self.trace_file_api_event(
            "SetFilePointer",
            args,
            cursor,
            step,
            eip,
            Some(&path),
            None,
            None,
            None,
            detail.clone(),
            state,
        );
        Ok(cursor)
    }

    fn shim_create_window(&mut self, args: &[u32], detail: &mut String) -> Result<u32> {
        let class_name = self.read_optional_string(args[1])?;
        let title = self.read_optional_string(args[2])?;
        let hwnd = self.runtime.next_hwnd;
        self.runtime.next_hwnd = self.runtime.next_hwnd.wrapping_add(4);
        let wnd_proc = self
            .runtime
            .class_wnd_procs
            .get(&class_name)
            .copied()
            .unwrap_or(0);
        self.runtime.windows.insert(
            hwnd,
            VirtualWindow {
                class_name: class_name.clone(),
                title: title.clone(),
                wnd_proc,
            },
        );
        self.runtime.active_hwnd = hwnd;
        self.enqueue_active_key_messages_for_hwnd(hwnd);
        *detail = format!(
            "virtual main window created: hwnd=0x{hwnd:08X}, class={class_name:?}, title={title:?}, wnd_proc=0x{wnd_proc:08X}"
        );
        Ok(hwnd)
    }

    fn shim_multibyte_to_widechar(&mut self, args: &[u32], detail: &mut String) -> Result<u32> {
        let src = args[2];
        let src_len = args[3] as i32;
        let dst = args[4];
        let dst_len = args[5] as usize;
        let text = if src == 0 {
            String::new()
        } else if src_len < 0 {
            self.image.read_c_string_va(src, 4096)?
        } else {
            let bytes = self.image.read_bytes_va(src, src_len as usize)?;
            String::from_utf8_lossy(&bytes).to_string()
        };
        let required = text.encode_utf16().count() + 1;
        if dst != 0 && dst_len != 0 {
            let mut out = Vec::new();
            for unit in text.encode_utf16().take(dst_len.saturating_sub(1)) {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out.extend_from_slice(&0u16.to_le_bytes());
            self.image.write_bytes_va(dst, &out)?;
        }
        *detail = format!("converted multibyte string len {}", text.len());
        Ok(required as u32)
    }

    fn shim_widechar_to_multibyte(&mut self, args: &[u32], detail: &mut String) -> Result<u32> {
        let src = args[2];
        let src_len = args[3] as i32;
        let dst = args[4];
        let dst_len = args[5] as usize;
        let mut units = Vec::new();
        if src != 0 {
            if src_len < 0 {
                for i in 0..4096 {
                    let unit = self.image.read_u16_va(src + i * 2)?;
                    if unit == 0 {
                        break;
                    }
                    units.push(unit);
                }
            } else {
                for i in 0..src_len as u32 {
                    units.push(self.image.read_u16_va(src + i * 2)?);
                }
            }
        }
        let text = String::from_utf16_lossy(&units);
        let required = text.len() + 1;
        if dst != 0 && dst_len != 0 {
            self.write_c_string_limited(dst, dst_len, &text)?;
        }
        *detail = format!("converted wide string len {}", text.len());
        Ok(required as u32)
    }

    fn resolve_asset_path(&self, requested: &str) -> Option<PathBuf> {
        let normalized = requested.replace('/', "\\");
        let file_name = Path::new(&normalized)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(requested);
        let direct = self.image.asset_root.join(file_name);
        if direct.is_file() {
            return Some(direct);
        }
        let lower = file_name.to_ascii_lowercase();
        for entry in fs::read_dir(&self.image.asset_root).ok()? {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?;
            if name.to_ascii_lowercase() == lower && path.is_file() {
                return Some(path);
            }
            if path.is_dir() {
                for child in fs::read_dir(&path).ok()? {
                    let child = child.ok()?.path();
                    let name = child.file_name()?.to_str()?;
                    if name.to_ascii_lowercase() == lower && child.is_file() {
                        return Some(child);
                    }
                }
            }
        }
        None
    }

    fn should_skip_direct_call(&self, target: u32) -> bool {
        (0x0043_8000..0x0043_A000).contains(&target)
    }

    fn skipped_call_return_value(&self, target: u32) -> u32 {
        match target {
            0x0043_8A00 => 1,
            _ => 0,
        }
    }

    fn read_rm32(&self, modrm: &ModRm) -> Result<u32> {
        if modrm.mod_bits == 3 {
            Ok(self.get_reg(Reg32::from_bits(modrm.rm)?))
        } else {
            self.image.read_u32_va(self.effective_address(modrm)?)
        }
    }

    fn read_rm16(&self, modrm: &ModRm) -> Result<u16> {
        if modrm.mod_bits == 3 {
            self.get_reg16(modrm.rm)
        } else {
            self.image.read_u16_va(self.effective_address(modrm)?)
        }
    }

    fn write_rm32(&mut self, modrm: &ModRm, value: u32) -> Result<()> {
        if modrm.mod_bits == 3 {
            self.set_reg(Reg32::from_bits(modrm.rm)?, value);
        } else {
            let addr = self.effective_address(modrm)?;
            self.image.write_u32_va(addr, value)?;
        }
        Ok(())
    }

    fn write_rm16(&mut self, modrm: &ModRm, value: u16) -> Result<()> {
        if modrm.mod_bits == 3 {
            self.set_reg16(modrm.rm, value)?;
        } else {
            let addr = self.effective_address(modrm)?;
            self.image.write_bytes_va(addr, &value.to_le_bytes())?;
        }
        Ok(())
    }

    fn read_rm8(&self, modrm: &ModRm) -> Result<u8> {
        if modrm.mod_bits == 3 {
            Ok(self.get_reg8(modrm.rm)?)
        } else {
            self.image.read_u8_va(self.effective_address(modrm)?)
        }
    }

    fn write_rm8(&mut self, modrm: &ModRm, value: u8) -> Result<()> {
        if modrm.mod_bits == 3 {
            self.set_reg8(modrm.rm, value)?;
        } else {
            let addr = self.effective_address(modrm)?;
            self.image.write_u8_va(addr, value)?;
        }
        Ok(())
    }

    fn set_logic_flags32(&mut self, result: u32) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if Self::even_parity(result as u8) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x8000_0000 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
    }

    fn set_logic_flags8(&mut self, result: u8) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if Self::even_parity(result) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x80 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
    }

    fn set_logic_flags16(&mut self, result: u16) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if Self::even_parity(result as u8) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x8000 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
    }

    fn set_sub_flags32(&mut self, lhs: u32, rhs: u32, result: u32) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if lhs < rhs {
            self.cpu.eflags |= FLAG_CF;
        }
        if Self::even_parity(result as u8) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x8000_0000 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        if ((lhs ^ rhs) & (lhs ^ result) & 0x8000_0000) != 0 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_sbb_flags32(&mut self, lhs: u32, rhs: u32, borrow: u32, result: u32) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if (lhs as u64) < (rhs as u64).saturating_add(borrow as u64) {
            self.cpu.eflags |= FLAG_CF;
        }
        if Self::even_parity(result as u8) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x8000_0000 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        let rhs_with_borrow = rhs.wrapping_add(borrow);
        if ((lhs ^ rhs_with_borrow) & (lhs ^ result) & 0x8000_0000) != 0 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_add_flags32(&mut self, lhs: u32, rhs: u32, result: u32) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if result < lhs {
            self.cpu.eflags |= FLAG_CF;
        }
        if Self::even_parity(result as u8) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x8000_0000 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        if (!(lhs ^ rhs) & (lhs ^ result) & 0x8000_0000) != 0 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_adc_flags32(&mut self, lhs: u32, rhs: u32, carry: u32, result: u32) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if (lhs as u64)
            .saturating_add(rhs as u64)
            .saturating_add(carry as u64)
            > u32::MAX as u64
        {
            self.cpu.eflags |= FLAG_CF;
        }
        if Self::even_parity(result as u8) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x8000_0000 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        let rhs_with_carry = rhs.wrapping_add(carry);
        if (!(lhs ^ rhs_with_carry) & (lhs ^ result) & 0x8000_0000) != 0 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_inc_flags16(&mut self, old: u16, result: u16) {
        let carry = self.cpu.eflags & FLAG_CF;
        self.cpu.eflags &= !(FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        self.cpu.eflags |= carry;
        if Self::even_parity(result as u8) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x8000 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        if old == 0x7fff {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_dec_flags16(&mut self, old: u16, result: u16) {
        let carry = self.cpu.eflags & FLAG_CF;
        self.cpu.eflags &= !(FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        self.cpu.eflags |= carry;
        if Self::even_parity(result as u8) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x8000 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        if old == 0x8000 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_inc_flags8(&mut self, old: u8, result: u8) {
        let carry = self.cpu.eflags & FLAG_CF;
        self.cpu.eflags &= !(FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        self.cpu.eflags |= carry;
        if Self::even_parity(result) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x80 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        if old == 0x7f {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_dec_flags8(&mut self, old: u8, result: u8) {
        let carry = self.cpu.eflags & FLAG_CF;
        self.cpu.eflags &= !(FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        self.cpu.eflags |= carry;
        if Self::even_parity(result) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x80 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        if old == 0x80 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_inc_flags32(&mut self, old: u32, result: u32) {
        let carry = self.cpu.eflags & FLAG_CF;
        self.cpu.eflags &= !(FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        self.cpu.eflags |= carry;
        if Self::even_parity(result as u8) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x8000_0000 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        if old == 0x7fff_ffff {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_dec_flags32(&mut self, old: u32, result: u32) {
        let carry = self.cpu.eflags & FLAG_CF;
        self.cpu.eflags &= !(FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        self.cpu.eflags |= carry;
        if Self::even_parity(result as u8) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x8000_0000 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        if old == 0x8000_0000 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_sub_flags8(&mut self, lhs: u8, rhs: u8, result: u8) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if lhs < rhs {
            self.cpu.eflags |= FLAG_CF;
        }
        if Self::even_parity(result) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x80 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        if ((lhs ^ rhs) & (lhs ^ result) & 0x80) != 0 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_add_flags8(&mut self, lhs: u8, rhs: u8, result: u8) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if result < lhs {
            self.cpu.eflags |= FLAG_CF;
        }
        if Self::even_parity(result) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x80 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        if (!(lhs ^ rhs) & (lhs ^ result) & 0x80) != 0 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_adc_flags8(&mut self, lhs: u8, rhs: u8, carry: u8, result: u8) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if (lhs as u16) + (rhs as u16) + (carry as u16) > u8::MAX as u16 {
            self.cpu.eflags |= FLAG_CF;
        }
        if Self::even_parity(result) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x80 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        let rhs_with_carry = rhs.wrapping_add(carry);
        if (!(lhs ^ rhs_with_carry) & (lhs ^ result) & 0x80) != 0 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn set_sbb_flags8(&mut self, lhs: u8, rhs: u8, borrow: u8, result: u8) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_PF | FLAG_OF | FLAG_ZF | FLAG_SF);
        if (lhs as u16) < (rhs as u16).saturating_add(borrow as u16) {
            self.cpu.eflags |= FLAG_CF;
        }
        if Self::even_parity(result) {
            self.cpu.eflags |= FLAG_PF;
        }
        if result == 0 {
            self.cpu.eflags |= FLAG_ZF;
        }
        if result & 0x80 != 0 {
            self.cpu.eflags |= FLAG_SF;
        }
        let rhs_with_borrow = rhs.wrapping_add(borrow);
        if ((lhs ^ rhs_with_borrow) & (lhs ^ result) & 0x80) != 0 {
            self.cpu.eflags |= FLAG_OF;
        }
    }

    fn even_parity(value: u8) -> bool {
        value.count_ones().is_multiple_of(2)
    }

    fn set_mul_flags(&mut self, high_part_used: bool) {
        self.cpu.eflags &= !(FLAG_CF | FLAG_OF);
        if high_part_used {
            self.cpu.eflags |= FLAG_CF | FLAG_OF;
        }
    }

    fn condition(&self, code: u8) -> Result<bool> {
        let cf = self.cpu.eflags & FLAG_CF != 0;
        let pf = self.cpu.eflags & FLAG_PF != 0;
        let zf = self.cpu.eflags & FLAG_ZF != 0;
        let sf = self.cpu.eflags & FLAG_SF != 0;
        let of = self.cpu.eflags & FLAG_OF != 0;
        Ok(match code {
            0x0 => of,
            0x1 => !of,
            0x2 => cf,
            0x3 => !cf,
            0x4 => zf,
            0x5 => !zf,
            0x6 => cf || zf,
            0x7 => !cf && !zf,
            0x8 => sf,
            0x9 => !sf,
            0xA => pf,
            0xB => !pf,
            0xC => sf != of,
            0xD => sf == of,
            0xE => zf || (sf != of),
            0xF => !zf && (sf == of),
            _ => {
                return Err(PeError::Format(format!(
                    "condition code 0x{code:X} is not implemented"
                )));
            }
        })
    }

    fn decode_modrm(&self, va: u32) -> Result<ModRm> {
        let byte = self.image.read_u8_va(va)?;
        let mod_bits = byte >> 6;
        let reg = (byte >> 3) & 0x07;
        let rm = byte & 0x07;
        let mut len = 1usize;
        let mut sib = None;
        if rm == 4 && mod_bits != 3 {
            let sib_byte = self.image.read_u8_va(va + len as u32)?;
            len += 1;
            sib = Some(Sib {
                scale: sib_byte >> 6,
                index: (sib_byte >> 3) & 0x07,
                base: sib_byte & 0x07,
            });
        }

        let needs_disp32 = mod_bits == 2
            || (mod_bits == 0 && rm == 5)
            || matches!(sib, Some(Sib { base: 5, .. }) if mod_bits == 0);
        let (disp, disp_len) = if needs_disp32 {
            (self.image.read_u32_va(va + len as u32)?, 4)
        } else if mod_bits == 1 {
            (
                self.image.read_u8_va(va + len as u32)? as i8 as i32 as u32,
                1,
            )
        } else {
            (0, 0)
        };
        len += disp_len;

        Ok(ModRm {
            mod_bits,
            reg,
            rm,
            disp,
            sib,
            len,
        })
    }

    fn effective_address(&self, modrm: &ModRm) -> Result<u32> {
        match (modrm.mod_bits, modrm.rm) {
            (_, 4) if modrm.sib.is_some() => {
                let sib = modrm.sib.expect("checked above");
                let base = if modrm.mod_bits == 0 && sib.base == 5 {
                    0
                } else {
                    self.get_reg(Reg32::from_bits(sib.base)?)
                };
                let index = if sib.index == 4 {
                    0
                } else {
                    self.get_reg(Reg32::from_bits(sib.index)?) << sib.scale
                };
                Ok(base.wrapping_add(index).wrapping_add(modrm.disp))
            }
            (0, 5) => Ok(modrm.disp),
            (0, rm) => {
                let base = self.get_reg(Reg32::from_bits(rm)?);
                Ok(base)
            }
            (1 | 2, rm) => {
                let base = self.get_reg(Reg32::from_bits(rm)?);
                Ok(base.wrapping_add(modrm.disp))
            }
            _ => Err(PeError::Format(
                "register-only ModRM does not have an effective address".into(),
            )),
        }
    }

    fn get_reg(&self, reg: Reg32) -> u32 {
        match reg {
            Reg32::Eax => self.cpu.eax,
            Reg32::Ecx => self.cpu.ecx,
            Reg32::Edx => self.cpu.edx,
            Reg32::Ebx => self.cpu.ebx,
            Reg32::Esp => self.cpu.esp,
            Reg32::Ebp => self.cpu.ebp,
            Reg32::Esi => self.cpu.esi,
            Reg32::Edi => self.cpu.edi,
        }
    }

    fn set_reg(&mut self, reg: Reg32, value: u32) {
        match reg {
            Reg32::Eax => self.cpu.eax = value,
            Reg32::Ecx => self.cpu.ecx = value,
            Reg32::Edx => self.cpu.edx = value,
            Reg32::Ebx => self.cpu.ebx = value,
            Reg32::Esp => self.cpu.esp = value,
            Reg32::Ebp => self.cpu.ebp = value,
            Reg32::Esi => self.cpu.esi = value,
            Reg32::Edi => self.cpu.edi = value,
        }
    }

    fn get_reg16(&self, bits: u8) -> Result<u16> {
        Ok((self.get_reg(Reg32::from_bits(bits)?) & 0xffff) as u16)
    }

    fn set_reg16(&mut self, bits: u8, value: u16) -> Result<()> {
        let reg = Reg32::from_bits(bits)?;
        let old = self.get_reg(reg);
        self.set_reg(reg, (old & 0xffff_0000) | value as u32);
        Ok(())
    }

    fn get_reg8(&self, bits: u8) -> Result<u8> {
        let value = match bits {
            0 => self.cpu.eax as u8,
            1 => self.cpu.ecx as u8,
            2 => self.cpu.edx as u8,
            3 => self.cpu.ebx as u8,
            4 => (self.cpu.eax >> 8) as u8,
            5 => (self.cpu.ecx >> 8) as u8,
            6 => (self.cpu.edx >> 8) as u8,
            7 => (self.cpu.ebx >> 8) as u8,
            _ => {
                return Err(PeError::Format(format!(
                    "invalid 8-bit register encoding {bits}"
                )));
            }
        };
        Ok(value)
    }

    fn set_reg8(&mut self, bits: u8, value: u8) -> Result<()> {
        match bits {
            0 => self.cpu.eax = (self.cpu.eax & 0xffff_ff00) | value as u32,
            1 => self.cpu.ecx = (self.cpu.ecx & 0xffff_ff00) | value as u32,
            2 => self.cpu.edx = (self.cpu.edx & 0xffff_ff00) | value as u32,
            3 => self.cpu.ebx = (self.cpu.ebx & 0xffff_ff00) | value as u32,
            4 => self.cpu.eax = (self.cpu.eax & 0xffff_00ff) | ((value as u32) << 8),
            5 => self.cpu.ecx = (self.cpu.ecx & 0xffff_00ff) | ((value as u32) << 8),
            6 => self.cpu.edx = (self.cpu.edx & 0xffff_00ff) | ((value as u32) << 8),
            7 => self.cpu.ebx = (self.cpu.ebx & 0xffff_00ff) | ((value as u32) << 8),
            _ => {
                return Err(PeError::Format(format!(
                    "invalid 8-bit register encoding {bits}"
                )));
            }
        }
        Ok(())
    }
}

enum StepResult {
    Continue(TraceEvent),
    MessageWait {
        step: usize,
        eip: u32,
        tick_count: u32,
    },
    ImportHit(TraceEvent, ImportCall),
    Unsupported(UnsupportedOpcode),
    UnsupportedApi(UnsupportedApi),
}

struct ImportCall {
    eip: u32,
    return_va: u32,
    thunk: ImportThunk,
}

enum ApiShimResult {
    Handled,
    MessageWait {
        step: usize,
        eip: u32,
        tick_count: u32,
    },
    Unsupported,
}

struct ModRm {
    mod_bits: u8,
    reg: u8,
    rm: u8,
    disp: u32,
    sib: Option<Sib>,
    len: usize,
}

#[derive(Debug, Clone, Copy)]
struct Sib {
    scale: u8,
    index: u8,
    base: u8,
}

pub(crate) fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
