use crate::audio::{MidiStreamCompletion, VirtualMidiStream, VirtualSoundBuffer};
use crate::wasm_api::{
    DebugSnapshot, MemoryWatchDebugSnapshot, MidiStreamDebugSnapshot,
    MidiStreamPendingDebugSnapshot, ScriptObjectDebugSnapshot, SoundBufferDebugSnapshot,
    SoundSlotDebugSnapshot,
};

#[derive(Debug, Clone, Default)]
pub(crate) struct DebugSnapshotParts {
    pub(crate) render_enabled: u32,
    pub(crate) logo_anim_enabled: u8,
    pub(crate) pending_palette_refresh: u32,
    pub(crate) message_queue_len: usize,
    pub(crate) timer_message_enabled: bool,
    pub(crate) timer_handle: u32,
    pub(crate) timer_message_id: u32,
    pub(crate) timer_message_wparam: u32,
    pub(crate) timer_period_ms: u32,
    pub(crate) last_timer_message_tick: u32,
    pub(crate) input_held_bits: u16,
    pub(crate) input_pressed_bits: u16,
    pub(crate) input_previous_bits: u16,
    pub(crate) internal_return: u8,
    pub(crate) internal_escape: u8,
    pub(crate) internal_space: u8,
    pub(crate) internal_z: u8,
    pub(crate) internal_x: u8,
    pub(crate) internal_c: u8,
    pub(crate) internal_shift: u8,
    pub(crate) internal_control: u8,
    pub(crate) internal_left: u8,
    pub(crate) internal_right: u8,
    pub(crate) internal_up: u8,
    pub(crate) internal_down: u8,
    pub(crate) sound_buffers: Vec<SoundBufferDebugSnapshot>,
    pub(crate) sound_slots: Vec<SoundSlotDebugSnapshot>,
    pub(crate) midi_streams: Vec<MidiStreamDebugSnapshot>,
    pub(crate) memory_watch: Vec<MemoryWatchDebugSnapshot>,
    pub(crate) script_objects: Vec<ScriptObjectDebugSnapshot>,
    pub(crate) last_lookup_table: u32,
    pub(crate) last_lookup_found: bool,
    pub(crate) last_lookup_target: String,
    pub(crate) last_lookup_probe: String,
}

pub(crate) fn assemble_debug_snapshot(parts: DebugSnapshotParts) -> DebugSnapshot {
    DebugSnapshot {
        render_enabled: parts.render_enabled,
        logo_anim_enabled: parts.logo_anim_enabled,
        pending_palette_refresh: parts.pending_palette_refresh,
        message_queue_len: parts.message_queue_len,
        timer_message_enabled: parts.timer_message_enabled,
        timer_handle: parts.timer_handle,
        timer_message_id: parts.timer_message_id,
        timer_message_wparam: parts.timer_message_wparam,
        timer_period_ms: parts.timer_period_ms,
        last_timer_message_tick: parts.last_timer_message_tick,
        input_held_bits: parts.input_held_bits,
        input_pressed_bits: parts.input_pressed_bits,
        input_previous_bits: parts.input_previous_bits,
        internal_return: parts.internal_return,
        internal_escape: parts.internal_escape,
        internal_space: parts.internal_space,
        internal_z: parts.internal_z,
        internal_x: parts.internal_x,
        internal_c: parts.internal_c,
        internal_shift: parts.internal_shift,
        internal_control: parts.internal_control,
        internal_left: parts.internal_left,
        internal_right: parts.internal_right,
        internal_up: parts.internal_up,
        internal_down: parts.internal_down,
        sound_buffers: parts.sound_buffers,
        sound_slots: parts.sound_slots,
        midi_streams: parts.midi_streams,
        memory_watch: parts.memory_watch,
        script_objects: parts.script_objects,
        last_lookup_table: parts.last_lookup_table,
        last_lookup_found: parts.last_lookup_found,
        last_lookup_target: parts.last_lookup_target,
        last_lookup_probe: parts.last_lookup_probe,
    }
}

pub(crate) fn sound_buffer_debug_snapshot(
    object: u32,
    buffer: &VirtualSoundBuffer,
) -> SoundBufferDebugSnapshot {
    SoundBufferDebugSnapshot {
        object,
        bytes: buffer.data.len(),
        cursor: buffer.cursor,
        playing: buffer.playing,
        looping: buffer.looping,
        volume: buffer.volume,
        pan: buffer.pan,
        frequency: buffer.frequency.max(buffer.format.samples_per_sec),
        channels: buffer.format.channels,
        bits_per_sample: buffer.format.bits_per_sample,
        play_started_tick: buffer.play_started_tick,
        last_play_frame: buffer.last_play_frame,
        last_stop_frame: buffer.last_stop_frame,
    }
}

pub(crate) fn midi_stream_debug_snapshot(
    handle: u32,
    stream: &VirtualMidiStream,
) -> MidiStreamDebugSnapshot {
    MidiStreamDebugSnapshot {
        handle,
        callback: stream.callback,
        instance: stream.instance,
        flags: stream.flags,
        tempo: stream.tempo,
        division: stream.division,
        pending_count: stream.pending.len(),
        queued_until_ms: stream.queued_until_ms,
        pending_headers: stream
            .pending
            .iter()
            .map(midi_stream_pending_debug_snapshot)
            .collect(),
        last_out_frame: stream.last_out_frame,
        last_done_frame: stream.last_done_frame,
    }
}

fn midi_stream_pending_debug_snapshot(
    pending: &MidiStreamCompletion,
) -> MidiStreamPendingDebugSnapshot {
    MidiStreamPendingDebugSnapshot {
        header: pending.header,
        due_tick: pending.due_tick,
        queued_frame: pending.queued_frame,
        duration_ms: pending.duration_ms,
        playback_duration_ms: pending.playback_duration_ms,
        byte_len: pending.byte_len,
        event_count: pending.event_count,
        tick_span: pending.tick_span,
    }
}

pub(crate) trait DebugMemoryReader {
    fn read_u8(&self, va: u32) -> u8;
    fn read_u16(&self, va: u32) -> u16;
    fn read_u32(&self, va: u32) -> u32;
    fn read_bytes(&self, va: u32, len: usize) -> Vec<u8>;
}

pub(crate) fn memory_watch_debug_snapshots(
    reader: &impl DebugMemoryReader,
) -> Vec<MemoryWatchDebugSnapshot> {
    MEMORY_WATCHES
        .iter()
        .map(|&(name, va)| MemoryWatchDebugSnapshot {
            name,
            va,
            u8_value: reader.read_u8(va),
            u16_value: reader.read_u16(va),
            u32_value: reader.read_u32(va),
        })
        .collect()
}

pub(crate) fn script_object_debug_snapshots(
    reader: &impl DebugMemoryReader,
) -> Vec<ScriptObjectDebugSnapshot> {
    (0..16)
        .filter_map(|index| {
            let object = reader.read_u32(OBJECT_TABLE_BASE + index * 4);
            if object == 0 {
                return None;
            }

            let script_ptr = reader.read_u32(object + 0xB0);
            let script_bytes = reader.read_bytes(script_ptr, 12);

            Some(ScriptObjectDebugSnapshot {
                index,
                object,
                flags: reader.read_u32(object),
                byte3: reader.read_u8(object + 0x03),
                word14: reader.read_u16(object + 0x14),
                sprite_state: reader.read_u32(object + 0x28),
                var_ptr: reader.read_u32(object + 0xA8),
                script_ptr,
                script_bytes,
                wait_ca: reader.read_u16(object + 0xCA),
                wait_cc: reader.read_u16(object + 0xCC),
                field_ce: reader.read_u32(object + 0xCE),
                field_da: reader.read_u32(object + 0xDA),
            })
        })
        .collect()
}

const OBJECT_TABLE_BASE: u32 = 0x0059_DD70;

const MEMORY_WATCHES: &[(&str, u32)] = &[
    ("input_held", 0x0059_E310),
    ("input_pressed", 0x0059_E312),
    ("input_previous", 0x0055_B2AC),
    ("dialog_wait_active", 0x0055_B128),
    ("dialog_continue_wait", 0x0055_B280),
    ("text_skip_pending", 0x0047_F1D0),
    ("text_skip_gate", 0x0047_F1D4),
    ("dialog_window_state", 0x0059_DB58),
    ("dialog_window_mode", 0x0059_DB5A),
    ("dialog_window_slot", 0x0059_DB5B),
    ("dialog_window_ce", 0x0059_DB5C),
    ("dialog_window_y", 0x0059_DB5E),
    ("dialog_sound_result", 0x0059_DD6C),
    ("music_enabled", 0x0051_0030),
    ("music_active_slot", 0x0051_0034),
    ("music_slot_count", 0x0051_0038),
    ("music_stream_started", 0x0051_0044),
    ("music_loop_enabled", 0x0051_0048),
    ("music_init_enabled", 0x0051_0050),
    ("music_status_code", 0x0057_4594),
    ("music_status_mode", 0x0057_459C),
    ("music_volume", 0x0057_45A4),
    ("object_0", 0x0059_DD70),
    ("object_1", 0x0059_DD74),
    ("object_2", 0x0059_DD78),
    ("object_3", 0x0059_DD7C),
    ("object_4", 0x0059_DD80),
    ("object_5", 0x0059_DD84),
    ("object_6", 0x0059_DD88),
    ("object_7", 0x0059_DD8C),
    ("object_8", 0x0059_DD90),
    ("object_9", 0x0059_DD94),
    ("object_10", 0x0059_DD98),
    ("object_11", 0x0059_DD9C),
    ("object_12", 0x0059_DDA0),
    ("object_13", 0x0059_DDA4),
    ("object_14", 0x0059_DDA8),
    ("object_15", 0x0059_DDAC),
    ("active_object", 0x0059_DD74),
    ("object_render_count", 0x0055_B584),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct FakeMemory {
        u8s: BTreeMap<u32, u8>,
        u16s: BTreeMap<u32, u16>,
        u32s: BTreeMap<u32, u32>,
        bytes: BTreeMap<u32, Vec<u8>>,
    }

    impl DebugMemoryReader for FakeMemory {
        fn read_u8(&self, va: u32) -> u8 {
            *self.u8s.get(&va).unwrap_or(&0)
        }

        fn read_u16(&self, va: u32) -> u16 {
            *self.u16s.get(&va).unwrap_or(&0)
        }

        fn read_u32(&self, va: u32) -> u32 {
            *self.u32s.get(&va).unwrap_or(&0)
        }

        fn read_bytes(&self, va: u32, len: usize) -> Vec<u8> {
            let mut bytes = self.bytes.get(&va).cloned().unwrap_or_default();
            bytes.truncate(len);
            bytes
        }
    }

    #[test]
    fn assemble_debug_snapshot_preserves_runtime_parts() {
        let snapshot = assemble_debug_snapshot(DebugSnapshotParts {
            render_enabled: 1,
            message_queue_len: 2,
            input_held_bits: 3,
            last_lookup_table: 4,
            last_lookup_found: true,
            last_lookup_target: "target".to_string(),
            last_lookup_probe: "probe".to_string(),
            memory_watch: vec![MemoryWatchDebugSnapshot {
                name: "watch",
                va: 0x1234,
                u8_value: 1,
                u16_value: 2,
                u32_value: 3,
            }],
            ..DebugSnapshotParts::default()
        });

        assert_eq!(snapshot.render_enabled, 1);
        assert_eq!(snapshot.message_queue_len, 2);
        assert_eq!(snapshot.input_held_bits, 3);
        assert_eq!(snapshot.last_lookup_table, 4);
        assert!(snapshot.last_lookup_found);
        assert_eq!(snapshot.last_lookup_target, "target");
        assert_eq!(snapshot.last_lookup_probe, "probe");
        assert_eq!(snapshot.memory_watch.len(), 1);
    }

    #[test]
    fn audio_debug_snapshots_preserve_buffer_and_midi_fields() {
        let buffer = VirtualSoundBuffer {
            flags: 0,
            data: vec![1, 2, 3],
            memory_va: 0x1000,
            cursor: 2,
            play_started_cursor: 1,
            play_started_tick: 55,
            playing: true,
            looping: false,
            last_play_frame: 7,
            last_stop_frame: 8,
            volume: -100,
            pan: 50,
            frequency: 44_100,
            format: crate::audio::SoundFormat {
                format_tag: 1,
                channels: 2,
                samples_per_sec: 22_050,
                avg_bytes_per_sec: 88_200,
                block_align: 4,
                bits_per_sample: 16,
            },
            last_lock: None,
            pcm_revision: 1,
            pcm_uploaded_revision: None,
        };
        let buffer_snapshot = sound_buffer_debug_snapshot(0xabc, &buffer);
        assert_eq!(buffer_snapshot.object, 0xabc);
        assert_eq!(buffer_snapshot.bytes, 3);
        assert_eq!(buffer_snapshot.cursor, 2);
        assert_eq!(buffer_snapshot.frequency, 44_100);
        assert_eq!(buffer_snapshot.channels, 2);
        assert_eq!(buffer_snapshot.bits_per_sample, 16);

        let stream = VirtualMidiStream {
            callback: 1,
            instance: 2,
            flags: 3,
            tempo: 500_000,
            division: 120,
            pending: vec![MidiStreamCompletion {
                header: 0x2000,
                due_tick: 99,
                queued_frame: 4,
                duration_ms: 5,
                playback_duration_ms: 6,
                byte_len: 7,
                event_count: 8,
                tick_span: 9,
            }],
            queued_until_ms: 10,
            last_out_frame: 11,
            last_done_frame: 12,
        };
        let stream_snapshot = midi_stream_debug_snapshot(0xdef, &stream);
        assert_eq!(stream_snapshot.handle, 0xdef);
        assert_eq!(stream_snapshot.pending_count, 1);
        assert_eq!(stream_snapshot.pending_headers[0].header, 0x2000);
        assert_eq!(stream_snapshot.pending_headers[0].playback_duration_ms, 6);
        assert_eq!(stream_snapshot.last_done_frame, 12);
    }

    #[test]
    fn memory_watch_snapshot_uses_stable_watch_list() {
        let mut memory = FakeMemory::default();
        memory.u8s.insert(0x0059_E310, 0x12);
        memory.u16s.insert(0x0059_E310, 0x3456);
        memory.u32s.insert(0x0059_E310, 0x789a_bcde);

        let snapshots = memory_watch_debug_snapshots(&memory);
        assert!(snapshots.len() >= 40);
        assert_eq!(snapshots[0].name, "input_held");
        assert_eq!(snapshots[0].va, 0x0059_E310);
        assert_eq!(snapshots[0].u8_value, 0x12);
        assert_eq!(snapshots[0].u16_value, 0x3456);
        assert_eq!(snapshots[0].u32_value, 0x789a_bcde);
    }

    #[test]
    fn script_object_snapshot_reads_known_object_fields() {
        let mut memory = FakeMemory::default();
        let object = 0x1000;
        let script = 0x3000;
        memory.u32s.insert(OBJECT_TABLE_BASE, object);
        memory.u32s.insert(object, 0x8000_0000);
        memory.u8s.insert(object + 0x03, 0x80);
        memory.u16s.insert(object + 0x14, 0x1234);
        memory.u32s.insert(object + 0x28, 0x42);
        memory.u32s.insert(object + 0xA8, 0x2000);
        memory.u32s.insert(object + 0xB0, script);
        memory.u16s.insert(object + 0xCA, 7);
        memory.u16s.insert(object + 0xCC, 8);
        memory.u32s.insert(object + 0xCE, 9);
        memory.u32s.insert(object + 0xDA, 10);
        memory.bytes.insert(script, vec![1, 2, 3, 4]);

        let snapshots = script_object_debug_snapshots(&memory);
        assert_eq!(snapshots.len(), 1);
        let snapshot = &snapshots[0];
        assert_eq!(snapshot.index, 0);
        assert_eq!(snapshot.object, object);
        assert_eq!(snapshot.flags, 0x8000_0000);
        assert_eq!(snapshot.byte3, 0x80);
        assert_eq!(snapshot.word14, 0x1234);
        assert_eq!(snapshot.sprite_state, 0x42);
        assert_eq!(snapshot.var_ptr, 0x2000);
        assert_eq!(snapshot.script_ptr, script);
        assert_eq!(snapshot.script_bytes, vec![1, 2, 3, 4]);
        assert_eq!(snapshot.wait_ca, 7);
        assert_eq!(snapshot.wait_cc, 8);
        assert_eq!(snapshot.field_ce, 9);
        assert_eq!(snapshot.field_da, 10);
    }
}
