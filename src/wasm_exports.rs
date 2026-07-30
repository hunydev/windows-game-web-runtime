use super::*;
use std::slice;
use std::sync::{Mutex, OnceLock};

const DEBUG_STATE_SLOT_LIMIT: usize = 8;
const DEBUG_STATE_SLOT_NAME_LIMIT: usize = 64;

struct WasmState {
    session: Option<RuntimeSession>,
    debug_state_slots: BTreeMap<String, RuntimeSession>,
    debug_state_slots_json: Vec<u8>,
    portable_recovery_bytes: Vec<u8>,
    frame: Option<FrameSnapshot>,
    last_run_json: Vec<u8>,
    render_debug_json: Vec<u8>,
    debug_snapshot_json: Vec<u8>,
    resource_stats_json: Vec<u8>,
    trace_export_json: Vec<u8>,
    text_overlay_json: Vec<u8>,
    audio_events_json: Vec<u8>,
    render_debug_enabled: bool,
    run_diagnostics_enabled: bool,
    error: Vec<u8>,
}

static STATE: OnceLock<Mutex<WasmState>> = OnceLock::new();

fn state() -> &'static Mutex<WasmState> {
    STATE.get_or_init(|| {
        Mutex::new(WasmState {
            session: None,
            debug_state_slots: BTreeMap::new(),
            debug_state_slots_json: Vec::new(),
            portable_recovery_bytes: Vec::new(),
            frame: None,
            last_run_json: Vec::new(),
            render_debug_json: Vec::new(),
            debug_snapshot_json: Vec::new(),
            resource_stats_json: Vec::new(),
            trace_export_json: Vec::new(),
            text_overlay_json: Vec::new(),
            audio_events_json: Vec::new(),
            render_debug_enabled: false,
            run_diagnostics_enabled: false,
            error: Vec::new(),
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_alloc(len: usize) -> *mut u8 {
    let mut buffer = Vec::<u8>::with_capacity(len);
    let ptr = buffer.as_mut_ptr();
    std::mem::forget(buffer);
    ptr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len != 0 {
        let _ = unsafe { Vec::from_raw_parts(ptr, 0, len) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_init(
    exe_ptr: *const u8,
    exe_len: usize,
    fld_ptr: *const u8,
    fld_len: usize,
    pcm_ptr: *const u8,
    pcm_len: usize,
    mid_ptr: *const u8,
    mid_len: usize,
) -> i32 {
    let result = (|| -> Result<RuntimeSession> {
        let exe = unsafe { copy_required(exe_ptr, exe_len, "program.exe") }?;
        let mut assets = Vec::new();
        unsafe { push_optional_asset(&mut assets, "GENSE.FLD", fld_ptr, fld_len) }?;
        unsafe { push_optional_asset(&mut assets, "pcmdata.wlk", pcm_ptr, pcm_len) }?;
        unsafe { push_optional_asset(&mut assets, "middata.mlk", mid_ptr, mid_len) }?;
        RuntimeSession::from_exe_bytes_with_assets(
            "program.exe",
            &exe,
            assets,
            TraceOptions {
                max_steps: usize::MAX,
                continue_after_imports: true,
                ..TraceOptions::default()
            },
        )
    })();

    match result {
        Ok(session) => {
            let mut guard = state().lock().expect("wasm runtime state poisoned");
            guard.session = Some(session);
            guard.debug_state_slots.clear();
            guard.debug_state_slots_json.clear();
            guard.portable_recovery_bytes.clear();
            guard.frame = None;
            guard.last_run_json.clear();
            guard.render_debug_json.clear();
            guard.debug_snapshot_json.clear();
            guard.resource_stats_json.clear();
            guard.trace_export_json.clear();
            guard.text_overlay_json.clear();
            guard.audio_events_json.clear();
            guard.run_diagnostics_enabled = false;
            guard.error.clear();
            0
        }
        Err(err) => {
            set_error(err.to_string());
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_virtual_file_len(path_ptr: *const u8, path_len: usize) -> i32 {
    let path = match unsafe { read_utf8_arg(path_ptr, path_len, "virtual file path") } {
        Ok(path) => path,
        Err(err) => {
            set_error(err.to_string());
            return -1;
        }
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_ref() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    let Some(len) = session.virtual_file_bytes(&path).map(<[u8]>::len) else {
        guard.error.clear();
        return -1;
    };
    if len > i32::MAX as usize {
        guard.error = format!("virtual file is too large: {path}").into_bytes();
        return -2;
    }
    guard.error.clear();
    len as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_virtual_file_read(
    path_ptr: *const u8,
    path_len: usize,
    out_ptr: *mut u8,
    out_len: usize,
) -> i32 {
    let path = match unsafe { read_utf8_arg(path_ptr, path_len, "virtual file path") } {
        Ok(path) => path,
        Err(err) => {
            set_error(err.to_string());
            return -1;
        }
    };
    let data = {
        let mut guard = state().lock().expect("wasm runtime state poisoned");
        let Some(session) = guard.session.as_ref() else {
            guard.error = b"runtime session is not initialized".to_vec();
            return -1;
        };
        let Some(data) = session.virtual_file_bytes(&path) else {
            guard.error.clear();
            return -1;
        };
        let len = data.len();
        if len > out_len {
            guard.error =
                format!("virtual file buffer too small for {path}: {len} > {out_len}").into_bytes();
            return -2;
        }
        if len > i32::MAX as usize {
            guard.error = format!("virtual file is too large: {path}").into_bytes();
            return -2;
        }
        let copied = data.to_vec();
        guard.error.clear();
        copied
    };
    if !data.is_empty() && out_ptr.is_null() {
        set_error(format!("virtual file output pointer is null for {path}"));
        return -2;
    }
    if !data.is_empty() {
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), out_ptr, data.len()) };
    }
    data.len() as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_virtual_file_write(
    path_ptr: *const u8,
    path_len: usize,
    data_ptr: *const u8,
    data_len: usize,
) -> i32 {
    let path = match unsafe { read_utf8_arg(path_ptr, path_len, "virtual file path") } {
        Ok(path) => path,
        Err(err) => {
            set_error(err.to_string());
            return -1;
        }
    };
    let data = if data_len == 0 {
        Vec::new()
    } else if data_ptr.is_null() {
        set_error(format!("virtual file data pointer is null for {path}"));
        return -1;
    } else {
        unsafe { slice::from_raw_parts(data_ptr, data_len) }.to_vec()
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    session.set_virtual_file_bytes(&path, data);
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_virtual_file_delete(path_ptr: *const u8, path_len: usize) -> i32 {
    let path = match unsafe { read_utf8_arg(path_ptr, path_len, "virtual file path") } {
        Ok(path) => path,
        Err(err) => {
            set_error(err.to_string());
            return -1;
        }
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    let deleted = session.delete_virtual_file(&path);
    guard.error.clear();
    if deleted { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_debug_state_save(name_ptr: *const u8, name_len: usize) -> i32 {
    let slot_name = match unsafe { read_debug_state_slot_name(name_ptr, name_len) } {
        Ok(name) => name,
        Err(err) => {
            set_error(err.to_string());
            return -1;
        }
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(snapshot) = guard.session.as_ref().cloned() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    if !guard.debug_state_slots.contains_key(&slot_name)
        && guard.debug_state_slots.len() >= DEBUG_STATE_SLOT_LIMIT
    {
        guard.error =
            format!("debug state slot limit reached: {DEBUG_STATE_SLOT_LIMIT}").into_bytes();
        return -2;
    }
    guard.debug_state_slots.insert(slot_name, snapshot);
    write_debug_state_slot_names(&mut guard);
    guard.error.clear();
    guard.debug_state_slots.len() as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_debug_state_load(name_ptr: *const u8, name_len: usize) -> i32 {
    let slot_name = match unsafe { read_debug_state_slot_name(name_ptr, name_len) } {
        Ok(name) => name,
        Err(err) => {
            set_error(err.to_string());
            return -1;
        }
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(mut snapshot) = guard.debug_state_slots.get(&slot_name).cloned() else {
        guard.error = format!("debug state slot not found: {slot_name}").into_bytes();
        return -1;
    };
    snapshot.runner.runtime.audio_events.clear();
    for buffer in snapshot.runner.runtime.sound_buffers.values_mut() {
        buffer.pcm_uploaded_revision = None;
    }
    snapshot
        .runner
        .runtime
        .audio_events
        .push(AudioEvent::Reset {
            frame_counter: snapshot.runner.runtime.frame_counter,
            reason: "debug_state_load",
        });
    guard.session = Some(snapshot);
    guard.frame = None;
    guard.last_run_json.clear();
    guard.render_debug_json.clear();
    guard.text_overlay_json.clear();
    guard.audio_events_json.clear();
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_debug_state_delete(name_ptr: *const u8, name_len: usize) -> i32 {
    let slot_name = match unsafe { read_debug_state_slot_name(name_ptr, name_len) } {
        Ok(name) => name,
        Err(err) => {
            set_error(err.to_string());
            return -1;
        }
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let deleted = guard.debug_state_slots.remove(&slot_name).is_some();
    write_debug_state_slot_names(&mut guard);
    guard.error.clear();
    if deleted { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_debug_state_slot_count() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.debug_state_slots.len()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_debug_state_slots_json() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    write_debug_state_slot_names(&mut guard);
    guard.error.clear();
    guard.debug_state_slots_json.len() as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_debug_state_slots_ptr() -> *const u8 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.debug_state_slots_json.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_debug_state_slots_len() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.debug_state_slots_json.len()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_portable_recovery_schema_version() -> u32 {
    RuntimeSession::portable_recovery_schema_version()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_portable_recovery_export() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let result = guard
        .session
        .as_ref()
        .ok_or_else(|| PeError::Format("runtime session is not initialized".into()))
        .and_then(RuntimeSession::export_portable_recovery_checkpoint);
    match result {
        Ok(bytes) => {
            if bytes.len() > i32::MAX as usize {
                guard.error = b"portable recovery checkpoint is too large".to_vec();
                return -2;
            }
            guard.portable_recovery_bytes = bytes;
            guard.error.clear();
            guard.portable_recovery_bytes.len() as i32
        }
        Err(error) => {
            guard.portable_recovery_bytes.clear();
            guard.error = error.to_string().into_bytes();
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_portable_recovery_ptr() -> *const u8 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.portable_recovery_bytes.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_portable_recovery_len() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.portable_recovery_bytes.len()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_portable_recovery_import(
    checkpoint_ptr: *const u8,
    checkpoint_len: usize,
) -> i32 {
    let checkpoint = if checkpoint_len == 0 {
        set_error("portable recovery checkpoint is empty".to_string());
        return -1;
    } else if checkpoint_ptr.is_null() {
        set_error("portable recovery checkpoint pointer is null".to_string());
        return -1;
    } else {
        unsafe { slice::from_raw_parts(checkpoint_ptr, checkpoint_len) }.to_vec()
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    if let Err(error) = session.import_portable_recovery_checkpoint(&checkpoint) {
        guard.error = error.to_string().into_bytes();
        return -1;
    }
    guard.portable_recovery_bytes.clear();
    guard.frame = None;
    guard.last_run_json.clear();
    guard.render_debug_json.clear();
    guard.debug_snapshot_json.clear();
    guard.resource_stats_json.clear();
    guard.text_overlay_json.clear();
    guard.audio_events_json.clear();
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_run_steps(max_steps: usize) -> i32 {
    run(max_steps, false)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_run_frame(max_steps: usize) -> i32 {
    run(max_steps, true)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_advance_time(millis: u32) -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    session.advance_time(millis);
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_seed_time(seed: u32) -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    session.seed_time(seed);
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_set_wall_clock_millis(low: u32, high: u32) -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    let epoch_millis = low as u64 | ((high as u64) << 32);
    session.set_wall_clock_millis(epoch_millis);
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_set_key_code(code: u32, down: i32) -> i32 {
    let Some(key) = VirtualKey::from_code(code) else {
        set_error(format!("unsupported virtual key code 0x{code:02X}"));
        return -1;
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    session.set_key(key, down != 0);
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_key_down(code: u32) -> i32 {
    let Some(key) = VirtualKey::from_code(code) else {
        return 0;
    };
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard
        .session
        .as_ref()
        .is_some_and(|session| session.key_is_down(key)) as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_frame_counter_low() -> u32 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard
        .session
        .as_ref()
        .map(|session| session.frame_counter() as u32)
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_save_revision() -> u32 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard
        .session
        .as_ref()
        .map(RuntimeSession::save_revision)
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_executed_steps() -> u32 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard
        .session
        .as_ref()
        .map(|session| session.executed_steps() as u32)
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_tick_count() -> u32 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard
        .session
        .as_ref()
        .map(RuntimeSession::tick_count)
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_eip() -> u32 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.session.as_ref().map(RuntimeSession::eip).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_reg_eax() -> u32 {
    with_cpu(|cpu| cpu.eax)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_reg_ebx() -> u32 {
    with_cpu(|cpu| cpu.ebx)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_reg_ecx() -> u32 {
    with_cpu(|cpu| cpu.ecx)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_reg_edx() -> u32 {
    with_cpu(|cpu| cpu.edx)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_reg_esi() -> u32 {
    with_cpu(|cpu| cpu.esi)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_reg_edi() -> u32 {
    with_cpu(|cpu| cpu.edi)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_reg_ebp() -> u32 {
    with_cpu(|cpu| cpu.ebp)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_reg_esp() -> u32 {
    with_cpu(|cpu| cpu.esp)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_reg_eflags() -> u32 {
    with_cpu(|cpu| cpu.eflags)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_stack_u32(index: u32) -> u32 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard
        .session
        .as_ref()
        .and_then(|session| {
            let va = session.runner.cpu.esp.wrapping_add(index.saturating_mul(4));
            session.runner.image.read_u32_va(va).ok()
        })
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_peek_u8(va: u32) -> u32 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard
        .session
        .as_ref()
        .and_then(|session| session.runner.image.read_u8_va(va).ok())
        .map(u32::from)
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_peek_u16(va: u32) -> u32 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard
        .session
        .as_ref()
        .and_then(|session| session.runner.image.read_u16_va(va).ok())
        .map(u32::from)
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_peek_u32(va: u32) -> u32 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard
        .session
        .as_ref()
        .and_then(|session| session.runner.image.read_u32_va(va).ok())
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_frame_width() -> u32 {
    with_frame(|frame| frame.width).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_frame_height() -> u32 {
    with_frame(|frame| frame.height).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_frame_rgba_ptr() -> *const u8 {
    with_frame(|frame| frame.rgba.as_ptr()).unwrap_or(std::ptr::null())
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_frame_rgba_len() -> usize {
    with_frame(|frame| frame.rgba.len()).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_frame_indexed_ptr() -> *const u8 {
    with_frame(|frame| {
        frame
            .indexed
            .as_ref()
            .map(|indexed| indexed.as_ptr())
            .unwrap_or(std::ptr::null())
    })
    .unwrap_or(std::ptr::null())
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_frame_indexed_len() -> usize {
    with_frame(|frame| {
        frame
            .indexed
            .as_ref()
            .map(|indexed| indexed.len())
            .unwrap_or(0)
    })
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_set_render_debug_enabled(enabled: i32) {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    guard.render_debug_enabled = enabled != 0;
    if !guard.render_debug_enabled {
        guard.render_debug_json.clear();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_set_api_call_logging_enabled(enabled: i32) {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    if let Some(session) = guard.session.as_mut() {
        session.set_api_call_logging_enabled(enabled != 0);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_set_runtime_diagnostics_enabled(enabled: i32) {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    guard.run_diagnostics_enabled = enabled != 0;
    if !guard.run_diagnostics_enabled {
        guard.last_run_json.clear();
        guard.debug_snapshot_json.clear();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_capture_render_debug() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_ref() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    guard.render_debug_json = match session.render_debug_snapshot() {
        Ok(snapshot) => serde_json::to_vec(&snapshot).unwrap_or_else(|err| {
            format!("{{\"error\":\"render debug serialization failed: {err}\"}}").into_bytes()
        }),
        Err(err) => format!("{{\"error\":\"render debug failed: {err}\"}}").into_bytes(),
    };
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_render_debug_ptr() -> *const u8 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.render_debug_json.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_render_debug_len() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.render_debug_json.len()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_capture_debug_snapshot() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_ref() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    guard.debug_snapshot_json =
        serde_json::to_vec(&session.debug_snapshot()).unwrap_or_else(|err| {
            format!("{{\"error\":\"debug snapshot serialization failed: {err}\"}}").into_bytes()
        });
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_debug_snapshot_ptr() -> *const u8 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.debug_snapshot_json.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_debug_snapshot_len() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.debug_snapshot_json.len()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_capture_resource_stats() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_ref() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    guard.resource_stats_json =
        serde_json::to_vec(&session.resource_stats()).unwrap_or_else(|err| {
            format!("{{\"error\":\"resource stats serialization failed: {err}\"}}").into_bytes()
        });
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_resource_stats_ptr() -> *const u8 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.resource_stats_json.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_resource_stats_len() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.resource_stats_json.len()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_trace_start(label_ptr: *const u8, label_len: usize) -> i32 {
    let label = if label_len == 0 {
        "trace".to_string()
    } else {
        match unsafe { read_utf8_arg(label_ptr, label_len, "trace label") } {
            Ok(label) => label,
            Err(err) => {
                set_error(err.to_string());
                return -1;
            }
        }
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    session.trace_start(label);
    guard.trace_export_json.clear();
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_trace_probe_start(label_ptr: *const u8, label_len: usize) -> i32 {
    let label = if label_len == 0 {
        "probe".to_string()
    } else {
        match unsafe { read_utf8_arg(label_ptr, label_len, "trace probe label") } {
            Ok(label) => label,
            Err(err) => {
                set_error(err.to_string());
                return -1;
            }
        }
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    session.trace_probe_start(label);
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_trace_probe_stop() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    session.trace_probe_stop();
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn runtime_trace_value_probe_start(
    config_ptr: *const u8,
    config_len: usize,
) -> i32 {
    let config = if config_len == 0 {
        "{}".to_string()
    } else {
        match unsafe { read_utf8_arg(config_ptr, config_len, "trace value probe config") } {
            Ok(config) => config,
            Err(err) => {
                set_error(err.to_string());
                return -1;
            }
        }
    };
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    match session.trace_value_probe_start(config) {
        Ok(()) => {
            guard.error.clear();
            0
        }
        Err(err) => {
            guard.error = err.to_string().into_bytes();
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_trace_value_probe_stop() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    session.trace_value_probe_stop();
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_trace_stop() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    session.trace_stop();
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_trace_clear() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    session.trace_clear();
    guard.trace_export_json.clear();
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_capture_trace_export() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_ref() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    guard.trace_export_json = serde_json::to_vec(&session.trace_export()).unwrap_or_else(|err| {
        format!("{{\"error\":\"trace export serialization failed: {err}\"}}").into_bytes()
    });
    guard.error.clear();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_trace_export_ptr() -> *const u8 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.trace_export_json.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_trace_export_len() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.trace_export_json.len()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_text_overlay_ptr() -> *const u8 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.text_overlay_json.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_text_overlay_len() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.text_overlay_json.len()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_drain_audio_events() -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let Some(session) = guard.session.as_mut() else {
        guard.error = b"runtime session is not initialized".to_vec();
        return -1;
    };
    let events = session.drain_audio_events();
    guard.audio_events_json = serde_json::to_vec(&events).unwrap_or_else(|err| {
        format!("{{\"error\":\"audio event serialization failed: {err}\"}}").into_bytes()
    });
    guard.error.clear();
    guard.audio_events_json.len() as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_audio_events_ptr() -> *const u8 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.audio_events_json.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_audio_events_len() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.audio_events_json.len()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_last_run_ptr() -> *const u8 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.last_run_json.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_last_run_len() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.last_run_json.len()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_error_ptr() -> *const u8 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.error.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn runtime_error_len() -> usize {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.error.len()
}

fn run(max_steps: usize, stop_on_frame_advance: bool) -> i32 {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    let render_debug_enabled = guard.render_debug_enabled;
    let run_diagnostics_enabled = guard.run_diagnostics_enabled;
    let text_overlay_empty = guard.text_overlay_json.is_empty();
    let (status, frame, text_overlay_json, render_debug_json, last_run_json) = {
        let Some(session) = guard.session.as_mut() else {
            guard.error = b"runtime session is not initialized".to_vec();
            return -1;
        };
        let result = if stop_on_frame_advance {
            session.run_frame_light(max_steps)
        } else {
            session.run_steps(max_steps)
        };
        match result {
            Ok(result) => {
                let status = result.stop_triage.code;
                let frame_advanced = result.frame_counter_after != result.frame_counter_before;
                let last_run_json = run_diagnostics_enabled.then(|| {
                    serde_json::to_vec(&WasmRunStatusSnapshot::from_run_result(status, &result))
                        .unwrap_or_else(|err| {
                            format!("{{\"error\":\"run status serialization failed: {err}\"}}")
                                .into_bytes()
                        })
                });
                let text_overlay_json =
                    (run_diagnostics_enabled || frame_advanced || text_overlay_empty).then(|| {
                        serde_json::to_vec(
                            &session.text_overlay_snapshot_for_frame(result.display_frame.as_ref()),
                        )
                        .unwrap_or_else(|err| {
                            format!("{{\"error\":\"text overlay serialization failed: {err}\"}}")
                                .into_bytes()
                        })
                    });
                let render_debug_json = if render_debug_enabled {
                    Some(match session.render_debug_snapshot() {
                        Ok(snapshot) => serde_json::to_vec(&snapshot).unwrap_or_else(|err| {
                            format!("{{\"error\":\"render debug serialization failed: {err}\"}}")
                                .into_bytes()
                        }),
                        Err(err) => {
                            format!("{{\"error\":\"render debug failed: {err}\"}}").into_bytes()
                        }
                    })
                } else {
                    None
                };
                (
                    status,
                    result.display_frame,
                    text_overlay_json,
                    render_debug_json,
                    last_run_json,
                )
            }
            Err(err) => {
                guard.error = err.to_string().into_bytes();
                return -1;
            }
        }
    };
    guard.frame = frame;
    if let Some(text_overlay_json) = text_overlay_json {
        guard.text_overlay_json = text_overlay_json;
    }
    if let Some(render_debug_json) = render_debug_json {
        guard.render_debug_json = render_debug_json;
    } else {
        guard.render_debug_json.clear();
    }
    if let Some(last_run_json) = last_run_json {
        guard.last_run_json = last_run_json;
    } else {
        guard.last_run_json.clear();
    }
    guard.error.clear();
    status
}

fn with_frame<T>(read: impl FnOnce(&FrameSnapshot) -> T) -> Option<T> {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard.frame.as_ref().map(read)
}

fn with_cpu(read: impl FnOnce(&CpuState) -> u32) -> u32 {
    let guard = state().lock().expect("wasm runtime state poisoned");
    guard
        .session
        .as_ref()
        .map(|session| read(&session.runner.cpu))
        .unwrap_or(0)
}

unsafe fn read_debug_state_slot_name(ptr: *const u8, len: usize) -> Result<String> {
    let raw = if len == 0 {
        String::new()
    } else {
        unsafe { read_utf8_arg(ptr, len, "debug state slot name") }?
    };
    let name = raw.trim();
    if name.is_empty() {
        return Ok("slot-1".to_string());
    }
    if name.len() > DEBUG_STATE_SLOT_NAME_LIMIT {
        return Err(PeError::Format(format!(
            "debug state slot name is too long: {} > {}",
            name.len(),
            DEBUG_STATE_SLOT_NAME_LIMIT
        )));
    }
    Ok(name.to_string())
}

fn write_debug_state_slot_names(guard: &mut WasmState) {
    let names = guard.debug_state_slots.keys().cloned().collect::<Vec<_>>();
    guard.debug_state_slots_json = serde_json::to_vec(&names).unwrap_or_else(|err| {
        format!("{{\"error\":\"debug state slot serialization failed: {err}\"}}").into_bytes()
    });
}

unsafe fn copy_required(ptr: *const u8, len: usize, label: &str) -> Result<Vec<u8>> {
    if ptr.is_null() || len == 0 {
        return Err(PeError::Format(format!("{label} bytes are required")));
    }
    Ok(unsafe { slice::from_raw_parts(ptr, len) }.to_vec())
}

unsafe fn read_utf8_arg(ptr: *const u8, len: usize, label: &str) -> Result<String> {
    if ptr.is_null() || len == 0 {
        return Err(PeError::Format(format!("{label} is required")));
    }
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|err| PeError::Format(format!("{label} is not valid UTF-8: {err}")))
}

unsafe fn push_optional_asset(
    assets: &mut Vec<(String, Vec<u8>)>,
    name: &str,
    ptr: *const u8,
    len: usize,
) -> Result<()> {
    if len == 0 {
        return Ok(());
    }
    if ptr.is_null() {
        return Err(PeError::Format(format!("{name} pointer is null")));
    }
    assets.push((
        name.to_string(),
        unsafe { slice::from_raw_parts(ptr, len) }.to_vec(),
    ));
    Ok(())
}

fn set_error(message: String) {
    let mut guard = state().lock().expect("wasm runtime state poisoned");
    guard.error = message.into_bytes();
}
