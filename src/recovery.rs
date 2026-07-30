use crate::audio::{VirtualMidiStream, VirtualSoundBuffer};
use crate::render::{VirtualDc, VirtualFont, VirtualPalette, VirtualSurface, VirtualTextDraw};
use crate::save::VirtualFile;
use crate::{
    AudioEvent, ComStub, CpuState, PeError, Result, RuntimeSession, RuntimeState, VirtualComObject,
    VirtualMessage, VirtualWindow,
};
use bincode::Options;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(crate) const PORTABLE_RECOVERY_FORMAT: &str = "runtime-portable-recovery-v1";
pub(crate) const PORTABLE_RECOVERY_SCHEMA_VERSION: u32 = 1;
const PORTABLE_RECOVERY_MAGIC: [u8; 8] = *b"HWANREC1";
const PORTABLE_RECOVERY_MAX_BYTES: usize = 192 * 1024 * 1024;
const PORTABLE_RECOVERY_ENVELOPE_HEADER_BYTES: usize = 8 + 4 + 32 + 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PortableRecoveryEnvelope {
    magic: [u8; 8],
    schema_version: u32,
    payload_sha256: [u8; 32],
    payload: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PortableRecoveryPayloadV1 {
    cpu: CpuState,
    step_counter: u64,
    image: Vec<u8>,
    stack: Vec<u8>,
    scratch_prefix: Vec<u8>,
    runtime: RecoveryRuntimeStateV1,
}

#[derive(Serialize)]
struct PortableRecoveryPayloadRefV1<'a> {
    cpu: &'a CpuState,
    step_counter: u64,
    image: &'a [u8],
    stack: &'a [u8],
    scratch_prefix: &'a [u8],
    runtime: RecoveryRuntimeStateRefV1<'a>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecoveryRuntimeStateV1 {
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
    fonts: BTreeMap<u32, VirtualFont>,
    process_heap: u32,
    command_line_va: Option<u32>,
    files: BTreeMap<u32, VirtualFile>,
    virtual_files: BTreeMap<String, Vec<u8>>,
    class_wnd_procs: BTreeMap<String, u32>,
    windows: BTreeMap<u32, VirtualWindow>,
    surfaces: BTreeMap<u32, VirtualSurface>,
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
    message_queue: Vec<VirtualMessage>,
    timer_message_enabled: bool,
    timer_handle: u32,
    timer_message_hwnd: u32,
    timer_message_id: u32,
    timer_message_wparam: u32,
    timer_message_lparam: u32,
    timer_period_ms: u32,
    last_timer_message_tick: u32,
}

#[derive(Serialize)]
struct RecoveryRuntimeStateRefV1<'a> {
    com_stubs: &'a BTreeMap<u32, ComStub>,
    com_objects: &'a BTreeMap<u32, VirtualComObject>,
    next_scratch: u32,
    heap_allocations: &'a BTreeMap<u32, usize>,
    heap_free_blocks: &'a [(u32, usize)],
    next_handle: u32,
    next_hwnd: u32,
    active_hwnd: u32,
    tick_count: u32,
    cpu_time_step_remainder: usize,
    time_seed_millis: u32,
    fonts: &'a BTreeMap<u32, VirtualFont>,
    process_heap: u32,
    command_line_va: Option<u32>,
    files: &'a BTreeMap<u32, VirtualFile>,
    virtual_files: &'a BTreeMap<String, Vec<u8>>,
    class_wnd_procs: &'a BTreeMap<String, u32>,
    windows: &'a BTreeMap<u32, VirtualWindow>,
    surfaces: &'a BTreeMap<u32, VirtualSurface>,
    palettes: &'a BTreeMap<u32, VirtualPalette>,
    sound_buffers: &'a BTreeMap<u32, VirtualSoundBuffer>,
    midi_streams: &'a BTreeMap<u32, VirtualMidiStream>,
    dcs: &'a BTreeMap<u32, VirtualDc>,
    text_draws: &'a [VirtualTextDraw],
    last_left_status_text: &'a Option<VirtualTextDraw>,
    display_width: u32,
    display_height: u32,
    display_bpp: u32,
    frame_counter: u64,
    last_frame_advance_source: u8,
    message_queue: &'a [VirtualMessage],
    timer_message_enabled: bool,
    timer_handle: u32,
    timer_message_hwnd: u32,
    timer_message_id: u32,
    timer_message_wparam: u32,
    timer_message_lparam: u32,
    timer_period_ms: u32,
    last_timer_message_tick: u32,
}

impl<'a> RecoveryRuntimeStateRefV1<'a> {
    fn capture(runtime: &'a RuntimeState) -> Self {
        Self {
            com_stubs: &runtime.com_stubs,
            com_objects: &runtime.com_objects,
            next_scratch: runtime.next_scratch,
            heap_allocations: &runtime.heap_allocations,
            heap_free_blocks: &runtime.heap_free_blocks,
            next_handle: runtime.next_handle,
            next_hwnd: runtime.next_hwnd,
            active_hwnd: runtime.active_hwnd,
            tick_count: runtime.tick_count,
            cpu_time_step_remainder: runtime.cpu_time_step_remainder,
            time_seed_millis: runtime.time_seed_millis,
            fonts: &runtime.fonts,
            process_heap: runtime.process_heap,
            command_line_va: runtime.command_line_va,
            files: &runtime.files,
            virtual_files: &runtime.virtual_files,
            class_wnd_procs: &runtime.class_wnd_procs,
            windows: &runtime.windows,
            surfaces: &runtime.surfaces,
            palettes: &runtime.palettes,
            sound_buffers: &runtime.sound_buffers,
            midi_streams: &runtime.midi_streams,
            dcs: &runtime.dcs,
            text_draws: &runtime.text_draws,
            last_left_status_text: &runtime.last_left_status_text,
            display_width: runtime.display_width,
            display_height: runtime.display_height,
            display_bpp: runtime.display_bpp,
            frame_counter: runtime.frame_counter,
            last_frame_advance_source: runtime.last_frame_advance_source,
            message_queue: &runtime.message_queue,
            timer_message_enabled: runtime.timer_message_enabled,
            timer_handle: runtime.timer_handle,
            timer_message_hwnd: runtime.timer_message_hwnd,
            timer_message_id: runtime.timer_message_id,
            timer_message_wparam: runtime.timer_message_wparam,
            timer_message_lparam: runtime.timer_message_lparam,
            timer_period_ms: runtime.timer_period_ms,
            last_timer_message_tick: runtime.last_timer_message_tick,
        }
    }
}

impl RecoveryRuntimeStateV1 {
    fn restore(self, runtime: &mut RuntimeState) {
        runtime.com_stubs = self.com_stubs;
        runtime.com_objects = self.com_objects;
        runtime.next_scratch = self.next_scratch;
        runtime.heap_allocations = self.heap_allocations;
        runtime.heap_free_blocks = self.heap_free_blocks;
        runtime.next_handle = self.next_handle;
        runtime.next_hwnd = self.next_hwnd;
        runtime.active_hwnd = self.active_hwnd;
        runtime.tick_count = self.tick_count;
        runtime.cpu_time_step_remainder = self.cpu_time_step_remainder;
        runtime.time_seed_millis = self.time_seed_millis;
        runtime.wall_clock_epoch_millis = None;
        runtime.fonts = self.fonts;
        runtime.process_heap = self.process_heap;
        runtime.command_line_va = self.command_line_va;
        runtime.files = self.files;
        runtime.virtual_files = self.virtual_files;
        runtime.class_wnd_procs = self.class_wnd_procs;
        runtime.windows = self.windows;
        runtime.surfaces = self.surfaces;
        runtime.palettes = self.palettes;
        runtime.sound_buffers = self.sound_buffers;
        for buffer in runtime.sound_buffers.values_mut() {
            buffer.pcm_uploaded_revision = None;
        }
        runtime.midi_streams = self.midi_streams;
        runtime.dcs = self.dcs;
        runtime.text_draws = self.text_draws;
        runtime.last_left_status_text = self.last_left_status_text;
        runtime.display_width = self.display_width;
        runtime.display_height = self.display_height;
        runtime.display_bpp = self.display_bpp;
        runtime.frame_counter = self.frame_counter;
        runtime.last_frame_advance_source = self.last_frame_advance_source;
        runtime.fast_sprite_blt_log_frame = u64::MAX;
        runtime.fast_sprite_blt_log_count = 0;
        runtime.keyboard_state = [0; 256];
        runtime.async_key_pressed = [false; 256];
        runtime.message_queue = self
            .message_queue
            .into_iter()
            .filter(|message| !matches!(message.message, 0x0100..=0x0102))
            .collect();
        runtime.next_input_event = 0;
        runtime.timer_message_enabled = self.timer_message_enabled;
        runtime.timer_handle = self.timer_handle;
        runtime.timer_message_hwnd = self.timer_message_hwnd;
        runtime.timer_message_id = self.timer_message_id;
        runtime.timer_message_wparam = self.timer_message_wparam;
        runtime.timer_message_lparam = self.timer_message_lparam;
        runtime.timer_period_ms = self.timer_period_ms;
        runtime.last_timer_message_tick = self.last_timer_message_tick;

        runtime.api_calls.clear();
        runtime.audio_api_calls.clear();
        runtime.audio_events.clear();
        runtime.audio_events.push(AudioEvent::Reset {
            frame_counter: runtime.frame_counter,
            reason: "portable_recovery_import",
        });
        runtime.save_revision = runtime.save_revision.wrapping_add(1);
        runtime.surface_labels.clear();
        runtime.resource_handles.clear();
        runtime.resource_memory_ranges.clear();
        runtime.last_lookup_table = 0;
        runtime.last_lookup_found = false;
        runtime.last_lookup_target.clear();
        runtime.last_lookup_probe.clear();
    }
}

pub(crate) fn export_checkpoint(session: &RuntimeSession) -> Result<Vec<u8>> {
    let scratch_used = session
        .runner
        .runtime
        .next_scratch
        .checked_sub(session.runner.image.scratch_base())
        .ok_or_else(|| {
            PeError::Format("portable recovery scratch cursor is below its base".into())
        })? as usize;
    let (image, stack, scratch_prefix) = session
        .runner
        .image
        .memory
        .recovery_region_slices(scratch_used)?;
    let payload = PortableRecoveryPayloadRefV1 {
        cpu: &session.runner.cpu,
        step_counter: session.step_counter as u64,
        image,
        stack,
        scratch_prefix,
        runtime: RecoveryRuntimeStateRefV1::capture(&session.runner.runtime),
    };
    let estimated_payload_bytes = image
        .len()
        .saturating_add(stack.len())
        .saturating_add(scratch_prefix.len())
        .saturating_add(1024 * 1024);
    let mut bytes = Vec::with_capacity(
        PORTABLE_RECOVERY_ENVELOPE_HEADER_BYTES.saturating_add(estimated_payload_bytes),
    );
    bytes.resize(PORTABLE_RECOVERY_ENVELOPE_HEADER_BYTES, 0);
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .serialize_into(&mut bytes, &payload)
        .map_err(|error| PeError::Format(format!("portable recovery encode failed: {error}")))?;
    let payload_bytes = &bytes[PORTABLE_RECOVERY_ENVELOPE_HEADER_BYTES..];
    let payload_sha256: [u8; 32] = Sha256::digest(payload_bytes).into();
    let payload_len = u64::try_from(payload_bytes.len())
        .map_err(|_| PeError::Format("portable recovery payload length overflow".into()))?;
    bytes[0..8].copy_from_slice(&PORTABLE_RECOVERY_MAGIC);
    bytes[8..12].copy_from_slice(&PORTABLE_RECOVERY_SCHEMA_VERSION.to_le_bytes());
    bytes[12..44].copy_from_slice(&payload_sha256);
    bytes[44..52].copy_from_slice(&payload_len.to_le_bytes());
    if bytes.len() > PORTABLE_RECOVERY_MAX_BYTES {
        return Err(PeError::Format(format!(
            "portable recovery checkpoint is too large: {} > {}",
            bytes.len(),
            PORTABLE_RECOVERY_MAX_BYTES
        )));
    }
    Ok(bytes)
}

pub(crate) fn import_checkpoint(session: &mut RuntimeSession, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() || bytes.len() > PORTABLE_RECOVERY_MAX_BYTES {
        return Err(PeError::Format(format!(
            "invalid portable recovery checkpoint size: {}",
            bytes.len()
        )));
    }
    let envelope: PortableRecoveryEnvelope = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(PORTABLE_RECOVERY_MAX_BYTES as u64)
        .reject_trailing_bytes()
        .deserialize(bytes)
        .map_err(|error| {
            PeError::Format(format!("portable recovery envelope decode failed: {error}"))
        })?;
    if envelope.magic != PORTABLE_RECOVERY_MAGIC {
        return Err(PeError::Format(
            "portable recovery checkpoint magic mismatch".into(),
        ));
    }
    if envelope.schema_version != PORTABLE_RECOVERY_SCHEMA_VERSION {
        return Err(PeError::Format(format!(
            "unsupported portable recovery schema: {}",
            envelope.schema_version
        )));
    }
    let actual_sha256: [u8; 32] = Sha256::digest(&envelope.payload).into();
    if actual_sha256 != envelope.payload_sha256 {
        return Err(PeError::Format(
            "portable recovery checkpoint checksum mismatch".into(),
        ));
    }
    let payload: PortableRecoveryPayloadV1 = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(PORTABLE_RECOVERY_MAX_BYTES as u64)
        .reject_trailing_bytes()
        .deserialize(&envelope.payload)
        .map_err(|error| {
            PeError::Format(format!("portable recovery payload decode failed: {error}"))
        })?;
    validate_payload(session, &payload)?;

    session
        .runner
        .image
        .memory
        .restore_regions_from_scratch_prefix(
            payload.image,
            payload.stack,
            payload.scratch_prefix,
        )?;
    session.runner.cpu = payload.cpu;
    session.step_counter = usize::try_from(payload.step_counter)
        .map_err(|_| PeError::Format("portable recovery step counter overflow".into()))?;
    payload.runtime.restore(&mut session.runner.runtime);
    session.runner.events.clear();
    Ok(())
}

fn validate_payload(session: &RuntimeSession, payload: &PortableRecoveryPayloadV1) -> Result<()> {
    let memory = &session.runner.image.memory;
    let expected_scratch = payload
        .runtime
        .next_scratch
        .checked_sub(session.runner.image.scratch_base())
        .ok_or_else(|| {
            PeError::Format("portable recovery scratch cursor is below its base".into())
        })? as usize;
    if expected_scratch != payload.scratch_prefix.len() {
        return Err(PeError::Format(format!(
            "portable recovery scratch cursor mismatch: {expected_scratch} != {}",
            payload.scratch_prefix.len()
        )));
    }
    if !memory.stack_contains(payload.cpu.esp) {
        return Err(PeError::Format(format!(
            "portable recovery stack pointer is outside the virtual stack: 0x{:08X}",
            payload.cpu.esp
        )));
    }
    if !memory.contains_va(payload.cpu.eip)
        && session
            .runner
            .image
            .import_by_stub_va(payload.cpu.eip)
            .is_none()
        && !payload.runtime.com_stubs.contains_key(&payload.cpu.eip)
    {
        return Err(PeError::Format(format!(
            "portable recovery instruction pointer is not mapped: 0x{:08X}",
            payload.cpu.eip
        )));
    }
    for (object, surface) in &payload.runtime.surfaces {
        let byte_len = surface
            .pitch
            .checked_mul(surface.height)
            .ok_or_else(|| PeError::Format(format!("surface 0x{object:08X} size overflow")))?;
        if byte_len != 0
            && (!memory.contains_va(surface.memory_va)
                || !memory.contains_va(surface.memory_va.saturating_add(byte_len - 1)))
        {
            return Err(PeError::Format(format!(
                "surface 0x{object:08X} memory is outside portable recovery memory"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TraceOptions, load_pe_image_bytes};
    use std::path::Path;

    fn minimal_session() -> RuntimeSession {
        let mut bytes = vec![0u8; 0x400];
        bytes[0..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&(0x80u32).to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        bytes[0x84..0x86].copy_from_slice(&(0x014cu16).to_le_bytes());
        bytes[0x86..0x88].copy_from_slice(&(0u16).to_le_bytes());
        bytes[0x94..0x96].copy_from_slice(&(0x00e0u16).to_le_bytes());
        bytes[0x96..0x98].copy_from_slice(&(0x010fu16).to_le_bytes());
        let optional = 0x98;
        bytes[optional..optional + 2].copy_from_slice(&(0x010bu16).to_le_bytes());
        bytes[optional + 16..optional + 20].copy_from_slice(&(0x1000u32).to_le_bytes());
        bytes[optional + 28..optional + 32].copy_from_slice(&(0x0040_0000u32).to_le_bytes());
        bytes[optional + 32..optional + 36].copy_from_slice(&(0x1000u32).to_le_bytes());
        bytes[optional + 36..optional + 40].copy_from_slice(&(0x200u32).to_le_bytes());
        bytes[optional + 56..optional + 60].copy_from_slice(&(0x3000u32).to_le_bytes());
        bytes[optional + 60..optional + 64].copy_from_slice(&(0x200u32).to_le_bytes());
        bytes[optional + 92..optional + 96].copy_from_slice(&(16u32).to_le_bytes());
        let image = load_pe_image_bytes(Path::new("test.exe"), &bytes).unwrap();
        RuntimeSession::from_loaded_image(image, TraceOptions::default()).unwrap()
    }

    #[test]
    fn portable_checkpoint_round_trip_restores_cpu_memory_and_runtime_state() {
        let mut session = minimal_session();
        session.runner.cpu.eax = 0x1234_5678;
        session.runner.cpu.eip = 0x0040_1000;
        session
            .runner
            .image
            .write_u32_va(0x0040_0200, 0xCAFE_BABE)
            .unwrap();
        session.runner.runtime.tick_count = 77;
        session.runner.runtime.frame_counter = 91;
        session.runner.runtime.keyboard_state[0x58] = 0x80;
        session.runner.runtime.virtual_files.insert(
            "savedata\\savedat1.dat".to_string(),
            b"portable-save".to_vec(),
        );
        session.step_counter = 1234;

        let checkpoint = export_checkpoint(&session).unwrap();
        session.runner.cpu.eax = 0;
        session.runner.image.write_u32_va(0x0040_0200, 0).unwrap();
        session.runner.runtime.tick_count = 0;
        session.runner.runtime.frame_counter = 0;
        session
            .runner
            .runtime
            .virtual_files
            .insert("savedata\\savedat1.dat".to_string(), b"changed".to_vec());
        session.step_counter = 0;

        import_checkpoint(&mut session, &checkpoint).unwrap();
        assert_eq!(session.runner.cpu.eax, 0x1234_5678);
        assert_eq!(
            session.runner.image.read_u32_va(0x0040_0200).unwrap(),
            0xCAFE_BABE
        );
        assert_eq!(session.runner.runtime.tick_count, 77);
        assert_eq!(session.runner.runtime.frame_counter, 91);
        assert_eq!(session.step_counter, 1234);
        assert_eq!(session.runner.runtime.keyboard_state[0x58], 0);
        assert_eq!(
            session
                .runner
                .runtime
                .virtual_files
                .get("savedata\\savedat1.dat")
                .map(Vec::as_slice),
            Some(b"portable-save".as_slice())
        );
        assert!(matches!(
            session.runner.runtime.audio_events.as_slice(),
            [AudioEvent::Reset {
                reason: "portable_recovery_import",
                ..
            }]
        ));
    }

    #[test]
    fn portable_checkpoint_rejects_corrupted_payload() {
        let session = minimal_session();
        let mut checkpoint = export_checkpoint(&session).unwrap();
        let last = checkpoint.len() - 1;
        checkpoint[last] ^= 0x55;
        let mut target = minimal_session();
        assert!(import_checkpoint(&mut target, &checkpoint).is_err());
    }

    #[test]
    fn portable_checkpoint_rejects_trailing_bytes() {
        let session = minimal_session();
        let mut checkpoint = export_checkpoint(&session).unwrap();
        checkpoint.extend_from_slice(b"trailing-data");
        let mut target = minimal_session();
        assert!(import_checkpoint(&mut target, &checkpoint).is_err());
    }
}
