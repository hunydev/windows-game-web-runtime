use serde::Serialize;

use crate::{ApiCallEvent, RuntimeStopReason, diagnostics};

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeRunResult {
    pub steps_executed: usize,
    pub frame_counter_before: u64,
    pub frame_counter_after: u64,
    pub eip: u32,
    pub stopped: RuntimeStopReason,
    pub stop_triage: diagnostics::RuntimeStopTriage,
    pub input_snapshot: RuntimeInputSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug_snapshot: Option<DebugSnapshot>,
    pub display_frame: Option<FrameSnapshot>,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Clone, Serialize)]
pub(crate) struct WasmRunStatusSnapshot {
    pub status: i32,
    pub stop_triage: diagnostics::RuntimeStopTriage,
    pub steps_executed: usize,
    pub frame_counter_before: u64,
    pub frame_counter_after: u64,
    pub eip: u32,
    pub stopped: RuntimeStopReason,
    pub input_snapshot: RuntimeInputSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug_snapshot: Option<DebugSnapshot>,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
impl WasmRunStatusSnapshot {
    pub(crate) fn from_run_result(status: i32, result: &RuntimeRunResult) -> Self {
        Self {
            status,
            stop_triage: result.stop_triage.clone(),
            steps_executed: result.steps_executed,
            frame_counter_before: result.frame_counter_before,
            frame_counter_after: result.frame_counter_after,
            eip: result.eip,
            stopped: result.stopped.clone(),
            input_snapshot: result.input_snapshot.clone(),
            debug_snapshot: result.debug_snapshot.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeInputSnapshot {
    pub keys_down: Vec<String>,
    pub raw_keyboard_state: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AudioEvent {
    Midi {
        frame_counter: u64,
        tick: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        stream_time_ms: Option<u32>,
        division: u32,
        status: u8,
        channel: u8,
        data1: u8,
        data2: u8,
        source: &'static str,
    },
    Tempo {
        frame_counter: u64,
        tick: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        stream_time_ms: Option<u32>,
        division: u32,
        microseconds_per_quarter: u32,
    },
    Volume {
        frame_counter: u64,
        left: u16,
        right: u16,
    },
    Stream {
        frame_counter: u64,
        action: &'static str,
    },
    Reset {
        frame_counter: u64,
        reason: &'static str,
    },
    PcmBuffer {
        frame_counter: u64,
        object: u32,
        revision: u32,
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        data: Vec<u8>,
    },
    Pcm {
        frame_counter: u64,
        object: u32,
        revision: u32,
        volume: i32,
        pan: i32,
        looped: bool,
        cursor: u32,
    },
    PcmStop {
        frame_counter: u64,
        object: u32,
    },
    PcmDispose {
        frame_counter: u64,
        object: u32,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct DebugSnapshot {
    pub render_enabled: u32,
    pub logo_anim_enabled: u8,
    pub pending_palette_refresh: u32,
    pub message_queue_len: usize,
    pub timer_message_enabled: bool,
    pub timer_handle: u32,
    pub timer_message_id: u32,
    pub timer_message_wparam: u32,
    pub timer_period_ms: u32,
    pub last_timer_message_tick: u32,
    pub input_held_bits: u16,
    pub input_pressed_bits: u16,
    pub input_previous_bits: u16,
    pub internal_return: u8,
    pub internal_escape: u8,
    pub internal_space: u8,
    pub internal_z: u8,
    pub internal_x: u8,
    pub internal_c: u8,
    pub internal_shift: u8,
    pub internal_control: u8,
    pub internal_left: u8,
    pub internal_right: u8,
    pub internal_up: u8,
    pub internal_down: u8,
    pub sound_buffers: Vec<SoundBufferDebugSnapshot>,
    pub sound_slots: Vec<SoundSlotDebugSnapshot>,
    pub midi_streams: Vec<MidiStreamDebugSnapshot>,
    pub memory_watch: Vec<MemoryWatchDebugSnapshot>,
    pub script_objects: Vec<ScriptObjectDebugSnapshot>,
    pub last_lookup_table: u32,
    pub last_lookup_found: bool,
    pub last_lookup_target: String,
    pub last_lookup_probe: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryWatchDebugSnapshot {
    pub name: &'static str,
    pub va: u32,
    pub u8_value: u8,
    pub u16_value: u16,
    pub u32_value: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScriptObjectDebugSnapshot {
    pub index: u32,
    pub object: u32,
    pub flags: u32,
    pub byte3: u8,
    pub word14: u16,
    pub sprite_state: u32,
    pub var_ptr: u32,
    pub script_ptr: u32,
    pub script_bytes: Vec<u8>,
    pub wait_ca: u16,
    pub wait_cc: u16,
    pub field_ce: u32,
    pub field_da: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SoundBufferDebugSnapshot {
    pub object: u32,
    pub bytes: usize,
    pub cursor: u32,
    pub playing: bool,
    pub looping: bool,
    pub volume: i32,
    pub pan: i32,
    pub frequency: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub play_started_tick: u32,
    pub last_play_frame: u64,
    pub last_stop_frame: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SoundSlotDebugSnapshot {
    pub index: u32,
    pub object: u32,
    pub active: u16,
    pub sound_id: u16,
    pub variant: u16,
    pub sequence: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct MidiStreamDebugSnapshot {
    pub handle: u32,
    pub callback: u32,
    pub instance: u32,
    pub flags: u32,
    pub tempo: u32,
    pub division: u32,
    pub pending_count: usize,
    pub pending_headers: Vec<MidiStreamPendingDebugSnapshot>,
    pub queued_until_ms: u32,
    pub last_out_frame: u64,
    pub last_done_frame: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MidiStreamPendingDebugSnapshot {
    pub header: u32,
    pub due_tick: u32,
    pub queued_frame: u64,
    pub duration_ms: u32,
    pub playback_duration_ms: u32,
    pub byte_len: u32,
    pub event_count: u32,
    pub tick_span: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct FrameSnapshot {
    pub width: u32,
    pub height: u32,
    pub frame_counter: u64,
    pub dirty: Option<FrameRect>,
    pub indexed: Option<Vec<u8>>,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderDebugSnapshot {
    pub frame_counter: u64,
    pub display_surface: Option<u32>,
    pub surfaces: Vec<SurfaceDebugSnapshot>,
    pub palettes: Vec<PaletteDebugSnapshot>,
    pub text_draws: Vec<TextDrawSnapshot>,
    pub api_call_count: usize,
    pub recent_api_calls: Vec<ApiCallEvent>,
    pub recent_audio_api_calls: Vec<ApiCallEvent>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TextOverlaySnapshot {
    pub frame_counter: u64,
    pub display_surface: Option<u32>,
    pub display_palette_max_channel: Option<u8>,
    pub surfaces: Vec<TextOverlaySurfaceSnapshot>,
    pub text_draws: Vec<TextDrawSnapshot>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct TextOverlaySurfaceSnapshot {
    pub object: u32,
    pub width: u32,
    pub height: u32,
    pub dirty: Option<FrameRect>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SurfaceDebugSnapshot {
    pub object: u32,
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    pub pitch: u32,
    pub expected_row_bytes: u32,
    pub caps: u32,
    pub is_primary: bool,
    pub is_backbuffer: bool,
    pub memory_va: u32,
    pub desc_flags: u32,
    pub palette: Option<u32>,
    pub palette_hash: Option<String>,
    pub visible_indexed_hash: Option<String>,
    pub visible_indexed_unique: Option<usize>,
    pub visible_indexed_top: Vec<IndexedValueCount>,
    pub visible_palette_top_entries: Vec<IndexedPaletteEntry>,
    pub visible_palette_nonzero_indices: Option<usize>,
    pub full_memory_hash: String,
    pub dirty: Option<FrameRect>,
    pub attached_surface: Option<u32>,
    pub source_color_key: Option<SurfaceColorKeySnapshot>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct IndexedValueCount {
    pub value: u8,
    pub count: usize,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct IndexedPaletteEntry {
    pub value: u8,
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct SurfaceColorKeySnapshot {
    pub low: u32,
    pub high: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TextDrawSnapshot {
    pub frame_counter: u64,
    pub surface: u32,
    pub x: i32,
    pub y: i32,
    pub colorref: u32,
    pub font_height: u32,
    pub font_width: u32,
    pub font_weight: u32,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PaletteDebugSnapshot {
    pub object: u32,
    pub entry_count: usize,
    pub nonzero_entries: usize,
    pub hash: String,
    pub entries: Vec<[u8; 3]>,
    pub first_entries: Vec<[u8; 3]>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct RuntimeResourceStats {
    pub surface_count: usize,
    pub palette_count: usize,
    pub sound_buffer_count: usize,
    pub midi_stream_count: usize,
    pub com_object_count: usize,
    pub com_stub_count: usize,
    pub heap_allocation_count: usize,
    pub heap_free_block_count: usize,
    pub scratch_used_bytes: u32,
    pub audio_event_count: usize,
    pub audio_api_call_count: usize,
    pub api_call_count: usize,
    pub text_draw_count: usize,
    pub message_queue_len: usize,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct FrameRect {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_event_serializes_with_stable_snake_case_tag() {
        let event = AudioEvent::Reset {
            frame_counter: 12,
            reason: "test",
        };

        let value = serde_json::to_value(event).unwrap();
        assert_eq!(value["type"], "reset");
        assert_eq!(value["frame_counter"], 12);
        assert_eq!(value["reason"], "test");
    }

    #[test]
    fn pcm_stop_event_serializes_for_browser_audio_routing() {
        let event = AudioEvent::PcmStop {
            frame_counter: 12,
            object: 0x1234,
        };

        let value = serde_json::to_value(event).unwrap();
        assert_eq!(value["type"], "pcm_stop");
        assert_eq!(value["frame_counter"], 12);
        assert_eq!(value["object"], 0x1234);
    }

    #[test]
    fn frame_rect_serializes_browser_debug_field_names() {
        let rect = FrameRect {
            left: 1,
            top: 2,
            right: 3,
            bottom: 4,
        };

        let value = serde_json::to_value(rect).unwrap();
        assert_eq!(value["left"], 1);
        assert_eq!(value["top"], 2);
        assert_eq!(value["right"], 3);
        assert_eq!(value["bottom"], 4);
    }

    #[test]
    fn wasm_run_status_snapshot_uses_browser_field_names() {
        let result = RuntimeRunResult {
            steps_executed: 7,
            frame_counter_before: 10,
            frame_counter_after: 11,
            eip: 0x0040_1000,
            stopped: RuntimeStopReason::StepBudget,
            stop_triage: diagnostics::classify_runtime_stop(&RuntimeStopReason::StepBudget),
            input_snapshot: RuntimeInputSnapshot {
                keys_down: vec!["Return".to_string()],
                raw_keyboard_state: vec![0, 1],
            },
            debug_snapshot: Some(empty_debug_snapshot()),
            display_frame: None,
        };

        let value =
            serde_json::to_value(WasmRunStatusSnapshot::from_run_result(5, &result)).unwrap();
        assert_eq!(value["status"], 5);
        assert_eq!(value["steps_executed"], 7);
        assert_eq!(value["frame_counter_before"], 10);
        assert_eq!(value["frame_counter_after"], 11);
        assert_eq!(value["eip"], 0x0040_1000);
        assert_eq!(value["input_snapshot"]["keys_down"][0], "Return");
    }

    fn empty_debug_snapshot() -> DebugSnapshot {
        DebugSnapshot {
            render_enabled: 0,
            logo_anim_enabled: 0,
            pending_palette_refresh: 0,
            message_queue_len: 0,
            timer_message_enabled: false,
            timer_handle: 0,
            timer_message_id: 0,
            timer_message_wparam: 0,
            timer_period_ms: 0,
            last_timer_message_tick: 0,
            input_held_bits: 0,
            input_pressed_bits: 0,
            input_previous_bits: 0,
            internal_return: 0,
            internal_escape: 0,
            internal_space: 0,
            internal_z: 0,
            internal_x: 0,
            internal_c: 0,
            internal_shift: 0,
            internal_control: 0,
            internal_left: 0,
            internal_right: 0,
            internal_up: 0,
            internal_down: 0,
            sound_buffers: Vec::new(),
            sound_slots: Vec::new(),
            midi_streams: Vec::new(),
            memory_watch: Vec::new(),
            script_objects: Vec::new(),
            last_lookup_table: 0,
            last_lookup_found: false,
            last_lookup_target: String::new(),
            last_lookup_probe: String::new(),
        }
    }
}
