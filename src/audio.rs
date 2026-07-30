use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct VirtualMidiStream {
    pub(crate) callback: u32,
    pub(crate) instance: u32,
    pub(crate) flags: u32,
    pub(crate) tempo: u32,
    pub(crate) division: u32,
    pub(crate) pending: Vec<MidiStreamCompletion>,
    pub(crate) queued_until_ms: u32,
    pub(crate) last_out_frame: u64,
    pub(crate) last_done_frame: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct MidiStreamCompletion {
    pub(crate) header: u32,
    pub(crate) due_tick: u32,
    pub(crate) queued_frame: u64,
    pub(crate) duration_ms: u32,
    pub(crate) playback_duration_ms: u32,
    pub(crate) byte_len: u32,
    pub(crate) event_count: u32,
    pub(crate) tick_span: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MidiStreamHeaderTiming {
    pub(crate) duration_ms: u32,
    pub(crate) playback_duration_ms: u32,
    pub(crate) ending_tempo: u32,
    pub(crate) byte_len: u32,
    pub(crate) event_count: u32,
    pub(crate) tick_span: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MidiStreamEvent {
    pub(crate) delta_ticks: u32,
    pub(crate) event: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScheduledMidiStreamEvent {
    pub(crate) tick: u32,
    pub(crate) stream_time_ms: u32,
    pub(crate) event: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MidiStreamHeaderEvents {
    pub(crate) events: Vec<MidiStreamEvent>,
    pub(crate) byte_len: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MidiStreamBlockAllocation {
    pub(crate) aligned_byte_len: u32,
    pub(crate) aligned_required_len: u32,
    pub(crate) needs_new_block: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MidiSinkRecord {
    pub(crate) marker: u32,
    pub(crate) event: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MidiSinkEvent {
    Short {
        tick: u32,
        status: u8,
        data1: u8,
        data2: u8,
    },
    Tempo {
        tick: u32,
        microseconds_per_quarter: u32,
    },
    Ignored {
        tick: u32,
        status: u8,
    },
}

pub(crate) trait MidiHeaderMemoryReader {
    fn read_midi_u32(&self, va: u32) -> crate::Result<u32>;
}

const MIDI_EMPTY_HEADER_DURATION_MS: u32 = 1_200;
const MIDI_MIN_TEMPO: u32 = 10_000;
const MIDI_MAX_TEMPO: u32 = 2_000_000;
const MIDI_STREAM_EVENT_LIMIT: usize = 4096;
const MIDIHDR_DATA_OFFSET: u32 = 0x00;
const MIDIHDR_BUFFER_LENGTH_OFFSET: u32 = 0x04;
const MIDIHDR_BYTES_RECORDED_OFFSET: u32 = 0x08;
pub(crate) const MIDI_STREAM_BLOCK_PAYLOAD_SIZE: u32 = 0x4000;
const DSBCAPS_PRIMARYBUFFER: u32 = 0x0000_0001;
const DSBSTATUS_PLAYING: u32 = 0x0000_0001;
const DSBSTATUS_LOOPING: u32 = 0x0000_0004;
const SOUND_FORMAT_ENCODED_SIZE: u32 = 18;

impl MidiStreamHeaderTiming {
    pub(crate) fn from_events(
        events: &[MidiStreamEvent],
        byte_len: u32,
        division: u32,
        initial_tempo: u32,
    ) -> Self {
        let summary = summarize_midi_stream_events(events, division, initial_tempo);
        if summary.event_count == 0 {
            return Self {
                duration_ms: MIDI_EMPTY_HEADER_DURATION_MS,
                playback_duration_ms: MIDI_EMPTY_HEADER_DURATION_MS,
                ending_tempo: summary.ending_tempo,
                byte_len,
                event_count: 0,
                tick_span: 0,
            };
        }

        let playback_duration_ms = us_to_ceil_ms(summary.total_us);
        Self {
            duration_ms: playback_duration_ms.clamp(48, 2_000),
            playback_duration_ms: playback_duration_ms.clamp(48, 60_000),
            ending_tempo: summary.ending_tempo,
            byte_len,
            event_count: summary.event_count,
            tick_span: summary.tick_span,
        }
    }
}

impl VirtualMidiStream {
    pub(crate) fn due_pending_index(&self, tick_count: u32) -> Option<usize> {
        self.pending
            .iter()
            .position(|pending| midi_tick_reached(tick_count, pending.due_tick))
    }
}

pub(crate) fn midi_tick_reached(now: u32, due: u32) -> bool {
    now.wrapping_sub(due) < 0x8000_0000
}

pub(crate) fn scheduled_midi_stream_events(
    events: &[MidiStreamEvent],
    stream_start_ms: u32,
    division: u32,
    initial_tempo: u32,
) -> Vec<ScheduledMidiStreamEvent> {
    let division = division.max(1);
    let mut tempo = clamp_midi_tempo(initial_tempo);
    let mut total_us = 0u64;
    let mut tick = 0u32;
    let mut scheduled = Vec::with_capacity(events.len().min(MIDI_STREAM_EVENT_LIMIT));

    for stream_event in events.iter().take(MIDI_STREAM_EVENT_LIMIT) {
        total_us =
            total_us.saturating_add(delta_ticks_to_us(stream_event.delta_ticks, tempo, division));
        tick = tick.saturating_add(stream_event.delta_ticks);
        let stream_time_ms = stream_start_ms.saturating_add(us_to_ceil_ms(total_us));
        scheduled.push(ScheduledMidiStreamEvent {
            tick,
            stream_time_ms,
            event: stream_event.event,
        });

        if midi_stream_event_type(stream_event.event) == 0x0100_0000 {
            let next_tempo = stream_event.event & 0x00ff_ffff;
            if next_tempo != 0 {
                tempo = clamp_midi_tempo(next_tempo);
            }
        }
    }

    scheduled
}

pub(crate) fn read_midi_stream_header_events(
    reader: &impl MidiHeaderMemoryReader,
    header: u32,
    strict: bool,
) -> crate::Result<Option<MidiStreamHeaderEvents>> {
    let Some((data_va, byte_len)) = midi_header_data_range(reader, header) else {
        return Ok(None);
    };
    let mut offset = 0u32;
    let mut event_count = 0usize;
    let mut events = Vec::new();

    while offset.saturating_add(12) <= byte_len && event_count < MIDI_STREAM_EVENT_LIMIT {
        let event_va = data_va.wrapping_add(offset);
        let delta_ticks = match reader.read_midi_u32(event_va) {
            Ok(value) => value,
            Err(error) if strict => return Err(error),
            Err(_) => break,
        };
        let event = match reader.read_midi_u32(event_va.wrapping_add(8)) {
            Ok(value) => value,
            Err(error) if strict => return Err(error),
            Err(_) => break,
        };
        events.push(MidiStreamEvent { delta_ticks, event });
        offset = offset.saturating_add(12);
        event_count += 1;
    }

    Ok(Some(MidiStreamHeaderEvents { events, byte_len }))
}

pub(crate) fn plan_midi_stream_block_allocation(
    tail: u32,
    stop: u32,
    remaining_bytes: u32,
    remaining_required: u32,
    byte_len: u32,
    required_len: u32,
) -> MidiStreamBlockAllocation {
    let aligned_byte_len = align_u32(byte_len, 4);
    let aligned_required_len = align_u32(required_len, 4);
    let needs_new_block = tail == 0
        || (stop != 0 && tail == stop)
        || remaining_bytes < aligned_byte_len
        || remaining_required < aligned_required_len;
    MidiStreamBlockAllocation {
        aligned_byte_len,
        aligned_required_len,
        needs_new_block,
    }
}

pub(crate) fn midi_stream_event_type(event: u32) -> u32 {
    event & 0xff00_0000
}

pub(crate) fn midi_stream_tempo_value(event: u32) -> Option<u32> {
    if midi_stream_event_type(event) != 0x0100_0000 {
        return None;
    }
    let tempo = event & 0x00ff_ffff;
    (tempo != 0).then(|| clamp_midi_tempo(tempo))
}

impl MidiSinkEvent {
    pub(crate) fn short(tick: u32, status: u8, data1: u8, data2: u8) -> Self {
        Self::Short {
            tick,
            status,
            data1,
            data2,
        }
    }

    pub(crate) fn tempo(tick: u32, bytes: [u8; 3]) -> Self {
        Self::Tempo {
            tick,
            microseconds_per_quarter: midi_tempo_from_bytes(bytes),
        }
    }

    pub(crate) fn ignored(tick: u32, status: u8) -> Self {
        Self::Ignored { tick, status }
    }

    pub(crate) fn record(self) -> Option<MidiSinkRecord> {
        match self {
            Self::Short {
                status,
                data1,
                data2,
                ..
            } => Some(MidiSinkRecord {
                marker: 0,
                event: pack_midi_short_event(status, data1, data2),
            }),
            Self::Tempo {
                microseconds_per_quarter,
                ..
            } => Some(MidiSinkRecord {
                marker: 0xffff_ffff,
                event: 0x0100_0000 | microseconds_per_quarter,
            }),
            Self::Ignored { .. } => None,
        }
    }

    pub(crate) fn allocation_failure_detail(self) -> String {
        match self {
            Self::Short { status, .. } => {
                format!("midi stream block allocation failed for short event 0x{status:02X}")
            }
            Self::Tempo { .. } => "midi stream block allocation failed for tempo event".to_string(),
            Self::Ignored { tick, status } => {
                format!(
                    "midi stream block allocation skipped for ignored tick={tick} status=0x{status:02X}"
                )
            }
        }
    }

    pub(crate) fn written_detail(self, delta_ticks: u32, record_va: u32) -> String {
        match self {
            Self::Short { status, .. } => {
                format!(
                    "wrote MIDIEVENT short delta={delta_ticks} at 0x{record_va:08X} status=0x{status:02X}"
                )
            }
            Self::Tempo { .. } => {
                format!("wrote MIDIEVENT tempo delta={delta_ticks} at 0x{record_va:08X}")
            }
            Self::Ignored { tick, status } => {
                format!("ignored MIDI stream event tick={tick} status=0x{status:02X}")
            }
        }
    }

    pub(crate) fn capture_detail(self) -> String {
        match self {
            Self::Short {
                tick,
                status,
                data1,
                data2,
            } => {
                format!(
                    "midi event tick={tick} status=0x{status:02X} data=0x{data1:02X},0x{data2:02X}"
                )
            }
            Self::Tempo {
                tick,
                microseconds_per_quarter,
            } => {
                format!("midi tempo tick={tick} us_per_quarter={microseconds_per_quarter}")
            }
            Self::Ignored { tick, status } => {
                format!("midi event ignored tick={tick} status=0x{status:02X}")
            }
        }
    }
}

fn pack_midi_short_event(status: u8, data1: u8, data2: u8) -> u32 {
    status as u32 | ((data1 as u32) << 8) | ((data2 as u32) << 16)
}

fn midi_tempo_from_bytes(bytes: [u8; 3]) -> u32 {
    ((bytes[0] as u32) << 16) | ((bytes[1] as u32) << 8) | bytes[2] as u32
}

#[derive(Debug, Clone, Copy)]
struct MidiStreamTimingSummary {
    total_us: u64,
    ending_tempo: u32,
    event_count: u32,
    tick_span: u32,
}

fn summarize_midi_stream_events(
    events: &[MidiStreamEvent],
    division: u32,
    initial_tempo: u32,
) -> MidiStreamTimingSummary {
    let division = division.max(1);
    let mut tempo = clamp_midi_tempo(initial_tempo);
    let mut total_us = 0u64;
    let mut event_count = 0u32;
    let mut tick_span = 0u32;

    for stream_event in events.iter().take(MIDI_STREAM_EVENT_LIMIT) {
        total_us =
            total_us.saturating_add(delta_ticks_to_us(stream_event.delta_ticks, tempo, division));
        tick_span = tick_span.saturating_add(stream_event.delta_ticks);

        if let Some(next_tempo) = midi_stream_tempo_value(stream_event.event) {
            tempo = next_tempo;
        }

        event_count = event_count.saturating_add(1);
    }

    MidiStreamTimingSummary {
        total_us,
        ending_tempo: tempo,
        event_count,
        tick_span,
    }
}

fn delta_ticks_to_us(delta_ticks: u32, tempo: u32, division: u32) -> u64 {
    (delta_ticks as u64)
        .saturating_mul(tempo as u64)
        .saturating_div(division.max(1) as u64)
}

fn us_to_ceil_ms(microseconds: u64) -> u32 {
    microseconds.div_ceil(1000).try_into().unwrap_or(u32::MAX)
}

fn clamp_midi_tempo(tempo: u32) -> u32 {
    tempo.clamp(MIDI_MIN_TEMPO, MIDI_MAX_TEMPO)
}

fn align_u32(value: u32, align: u32) -> u32 {
    let mask = align.max(1) - 1;
    value.wrapping_add(mask) & !mask
}

fn midi_header_data_range(reader: &impl MidiHeaderMemoryReader, header: u32) -> Option<(u32, u32)> {
    if header == 0 {
        return None;
    }
    let data_va = reader
        .read_midi_u32(header.wrapping_add(MIDIHDR_DATA_OFFSET))
        .ok()?;
    let buffer_len = reader
        .read_midi_u32(header.wrapping_add(MIDIHDR_BUFFER_LENGTH_OFFSET))
        .ok()
        .unwrap_or(0);
    let recorded_len = reader
        .read_midi_u32(header.wrapping_add(MIDIHDR_BYTES_RECORDED_OFFSET))
        .ok()
        .unwrap_or(0);
    let byte_len = if recorded_len != 0 {
        recorded_len
    } else {
        buffer_len
    }
    .min(MIDI_STREAM_BLOCK_PAYLOAD_SIZE);
    if data_va == 0 || byte_len < 12 {
        return None;
    }
    Some((data_va, byte_len))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct SoundFormat {
    pub(crate) format_tag: u16,
    pub(crate) channels: u16,
    pub(crate) samples_per_sec: u32,
    pub(crate) avg_bytes_per_sec: u32,
    pub(crate) block_align: u16,
    pub(crate) bits_per_sample: u16,
}

impl SoundFormat {
    pub(crate) fn encoded_size() -> u32 {
        SOUND_FORMAT_ENCODED_SIZE
    }

    pub(crate) fn default_pcm() -> Self {
        Self {
            format_tag: 1,
            channels: 2,
            samples_per_sec: 22_050,
            avg_bytes_per_sec: 88_200,
            block_align: 4,
            bits_per_sample: 16,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PcmPlaybackPayload {
    pub(crate) revision: u32,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) bits_per_sample: u16,
    pub(crate) volume: i32,
    pub(crate) pan: i32,
    pub(crate) looped: bool,
    pub(crate) cursor: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SoundBufferCaps {
    pub(crate) size: u32,
    pub(crate) flags: u32,
    pub(crate) buffer_bytes: u32,
    pub(crate) unlock_transfer_rate: u32,
    pub(crate) play_cpu_overhead: u32,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub(crate) struct SoundLock {
    pub(crate) ptr1: u32,
    pub(crate) offset1: u32,
    pub(crate) bytes1: u32,
    pub(crate) ptr2: u32,
    pub(crate) offset2: u32,
    pub(crate) bytes2: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct VirtualSoundBuffer {
    pub(crate) flags: u32,
    pub(crate) data: Vec<u8>,
    pub(crate) memory_va: u32,
    pub(crate) cursor: u32,
    pub(crate) play_started_cursor: u32,
    pub(crate) play_started_tick: u32,
    pub(crate) playing: bool,
    pub(crate) looping: bool,
    pub(crate) last_play_frame: u64,
    pub(crate) last_stop_frame: u64,
    pub(crate) volume: i32,
    pub(crate) pan: i32,
    pub(crate) frequency: u32,
    pub(crate) format: SoundFormat,
    pub(crate) last_lock: Option<SoundLock>,
    #[serde(skip)]
    pub(crate) pcm_revision: u32,
    #[serde(skip)]
    pub(crate) pcm_uploaded_revision: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SoundPlaybackAdvance {
    Inactive,
    Complete,
    Cursor(u32),
}

impl VirtualSoundBuffer {
    pub(crate) fn is_primary_or_empty(&self) -> bool {
        self.flags & DSBCAPS_PRIMARYBUFFER != 0 || self.data.is_empty()
    }

    pub(crate) fn status_bits(&self) -> u32 {
        let mut status = 0;
        if self.playing {
            status |= DSBSTATUS_PLAYING;
        }
        if self.looping {
            status |= DSBSTATUS_LOOPING;
        }
        status
    }

    pub(crate) fn caps(&self) -> SoundBufferCaps {
        SoundBufferCaps {
            size: 20,
            flags: self.flags,
            buffer_bytes: self.data.len() as u32,
            unlock_transfer_rate: 0,
            play_cpu_overhead: 0,
        }
    }

    pub(crate) fn effective_sample_rate(&self) -> u32 {
        self.frequency.max(self.format.samples_per_sec)
    }

    pub(crate) fn pcm_playback_payload(&self, looped: bool) -> Option<PcmPlaybackPayload> {
        if self.is_primary_or_empty() {
            return None;
        }

        Some(PcmPlaybackPayload {
            revision: self.pcm_revision.max(1),
            sample_rate: self.effective_sample_rate(),
            channels: self.format.channels,
            bits_per_sample: self.format.bits_per_sample,
            volume: self.volume,
            pan: self.pan,
            looped,
            cursor: self.cursor.min(self.data.len() as u32),
        })
    }

    pub(crate) fn invalidate_pcm_upload(&mut self) {
        self.pcm_revision = self.pcm_revision.wrapping_add(1).max(1);
        self.pcm_uploaded_revision = None;
    }

    pub(crate) fn start_playback(&mut self, looped: bool, tick_count: u32, frame_counter: u64) {
        self.playing = true;
        self.looping = looped;
        self.play_started_cursor = self.cursor;
        self.play_started_tick = tick_count;
        self.last_play_frame = frame_counter;
    }

    pub(crate) fn bytes_per_second(&self) -> u32 {
        let derived = self
            .format
            .samples_per_sec
            .saturating_mul(self.format.block_align as u32);
        self.format
            .avg_bytes_per_sec
            .max(derived)
            .max(self.frequency.max(self.format.samples_per_sec))
            .max(1)
    }

    pub(crate) fn playback_advance_at(&self, tick_count: u32) -> SoundPlaybackAdvance {
        if !self.playing || self.data.is_empty() {
            return SoundPlaybackAdvance::Inactive;
        }

        let elapsed_ms = tick_count.wrapping_sub(self.play_started_tick);
        let advanced =
            ((elapsed_ms as u64).saturating_mul(self.bytes_per_second() as u64) / 1000) as u32;
        let len = self.data.len() as u32;

        if self.looping {
            return SoundPlaybackAdvance::Cursor(
                self.play_started_cursor.wrapping_add(advanced) % len,
            );
        }
        if advanced >= len {
            SoundPlaybackAdvance::Complete
        } else {
            SoundPlaybackAdvance::Cursor(self.play_started_cursor.wrapping_add(advanced) % len)
        }
    }

    pub(crate) fn write_cursor_from(&self, cursor: u32) -> u32 {
        let len = self.data.len().max(1) as u32;
        let ahead = self.format.avg_bytes_per_sec.max(1) / 10;
        cursor.wrapping_add(ahead) % len
    }

    pub(crate) fn lock_region(
        &self,
        requested_offset: u32,
        requested_bytes: u32,
        entire_buffer: bool,
    ) -> Option<SoundLock> {
        let size = self.data.len() as u32;
        if size == 0 || self.memory_va == 0 {
            return None;
        }

        let offset = if entire_buffer {
            0
        } else {
            requested_offset % size
        };
        let requested = if entire_buffer || requested_bytes == 0 {
            size
        } else {
            requested_bytes.min(size)
        };
        let bytes1 = requested.min(size - offset);
        let bytes2 = requested.saturating_sub(bytes1).min(size);
        let ptr1 = self.memory_va + offset;
        let ptr2 = if bytes2 != 0 { self.memory_va } else { 0 };
        Some(SoundLock {
            ptr1,
            offset1: offset,
            bytes1,
            ptr2,
            offset2: 0,
            bytes2,
        })
    }

    pub(crate) fn apply_unlock_chunks(
        &mut self,
        lock: SoundLock,
        ptr1: u32,
        chunk1: &[u8],
        ptr2: u32,
        chunk2: &[u8],
    ) {
        let mut changed = false;
        if ptr1 == lock.ptr1 && !chunk1.is_empty() {
            let start = lock.offset1 as usize;
            let end = start.saturating_add(chunk1.len()).min(self.data.len());
            self.data[start..end].copy_from_slice(&chunk1[..end - start]);
            changed |= end > start;
        }
        if ptr2 == lock.ptr2 && !chunk2.is_empty() {
            let start = lock.offset2 as usize;
            let end = start.saturating_add(chunk2.len()).min(self.data.len());
            self.data[start..end].copy_from_slice(&chunk2[..end - start]);
            changed |= end > start;
        }
        if changed {
            self.invalidate_pcm_upload();
        }
        self.last_lock = None;
    }

    pub(crate) fn set_current_position(&mut self, position: u32, tick_count: u32) {
        let len = self.data.len().max(1) as u32;
        self.cursor = position % len;
        if self.playing {
            self.play_started_cursor = self.cursor;
            self.play_started_tick = tick_count;
        }
    }

    pub(crate) fn stop(&mut self, frame_counter: u64) {
        self.playing = false;
        self.looping = false;
        self.cursor = 0;
        self.last_stop_frame = frame_counter;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_pcm_matches_legacy_directsound_fallback() {
        let format = SoundFormat::default_pcm();
        assert_eq!(format.format_tag, 1);
        assert_eq!(format.channels, 2);
        assert_eq!(format.samples_per_sec, 22_050);
        assert_eq!(format.avg_bytes_per_sec, 88_200);
        assert_eq!(format.block_align, 4);
        assert_eq!(format.bits_per_sample, 16);
    }

    #[test]
    fn sound_buffer_bytes_per_second_uses_safest_available_rate() {
        let mut buffer = VirtualSoundBuffer {
            flags: 0,
            data: vec![0; 128],
            memory_va: 0,
            cursor: 0,
            play_started_cursor: 0,
            play_started_tick: 0,
            playing: false,
            looping: false,
            last_play_frame: 0,
            last_stop_frame: 0,
            volume: 0,
            pan: 0,
            frequency: 11_025,
            format: SoundFormat {
                format_tag: 1,
                channels: 1,
                samples_per_sec: 22_050,
                avg_bytes_per_sec: 0,
                block_align: 2,
                bits_per_sample: 16,
            },
            last_lock: None,
            pcm_revision: 1,
            pcm_uploaded_revision: None,
        };
        assert_eq!(buffer.bytes_per_second(), 44_100);

        buffer.format.avg_bytes_per_sec = 96_000;
        assert_eq!(buffer.bytes_per_second(), 96_000);

        buffer.frequency = 120_000;
        assert_eq!(buffer.bytes_per_second(), 120_000);
    }

    #[test]
    fn playback_advance_reports_cursor_or_completion() {
        let mut buffer = VirtualSoundBuffer {
            flags: 0,
            data: vec![0; 1_000],
            memory_va: 0,
            cursor: 400,
            play_started_cursor: 400,
            play_started_tick: 1_000,
            playing: true,
            looping: false,
            last_play_frame: 0,
            last_stop_frame: 0,
            volume: 0,
            pan: 0,
            frequency: 1_000,
            format: SoundFormat {
                format_tag: 1,
                channels: 1,
                samples_per_sec: 1_000,
                avg_bytes_per_sec: 1_000,
                block_align: 1,
                bits_per_sample: 8,
            },
            last_lock: None,
            pcm_revision: 1,
            pcm_uploaded_revision: None,
        };

        assert_eq!(
            buffer.playback_advance_at(1_100),
            SoundPlaybackAdvance::Cursor(500)
        );
        assert_eq!(
            buffer.playback_advance_at(2_000),
            SoundPlaybackAdvance::Complete
        );

        buffer.looping = true;
        assert_eq!(
            buffer.playback_advance_at(2_000),
            SoundPlaybackAdvance::Cursor(400)
        );
    }

    #[test]
    fn cursor_mutators_preserve_playback_origin_when_needed() {
        let mut buffer = VirtualSoundBuffer {
            flags: 0,
            data: vec![0; 100],
            memory_va: 0,
            cursor: 0,
            play_started_cursor: 0,
            play_started_tick: 10,
            playing: true,
            looping: false,
            last_play_frame: 0,
            last_stop_frame: 0,
            volume: 0,
            pan: 0,
            frequency: 10,
            format: SoundFormat {
                format_tag: 1,
                channels: 1,
                samples_per_sec: 10,
                avg_bytes_per_sec: 100,
                block_align: 1,
                bits_per_sample: 8,
            },
            last_lock: None,
            pcm_revision: 1,
            pcm_uploaded_revision: None,
        };

        buffer.set_current_position(250, 99);
        assert_eq!(buffer.cursor, 50);
        assert_eq!(buffer.play_started_cursor, 50);
        assert_eq!(buffer.play_started_tick, 99);
        assert_eq!(buffer.write_cursor_from(95), 5);

        buffer.stop(123);
        assert_eq!(buffer.cursor, 0);
        assert!(!buffer.playing);
        assert!(!buffer.looping);
        assert_eq!(buffer.last_stop_frame, 123);
    }

    #[test]
    fn sound_buffer_status_caps_and_pcm_payload_are_pure_views() {
        let mut buffer = VirtualSoundBuffer {
            flags: 0x20,
            data: vec![1, 2, 3, 4],
            memory_va: 0x2000,
            cursor: 2,
            play_started_cursor: 0,
            play_started_tick: 0,
            playing: true,
            looping: true,
            last_play_frame: 0,
            last_stop_frame: 0,
            volume: -300,
            pan: 25,
            frequency: 44_100,
            format: SoundFormat {
                format_tag: 1,
                channels: 2,
                samples_per_sec: 22_050,
                avg_bytes_per_sec: 88_200,
                block_align: 4,
                bits_per_sample: 16,
            },
            last_lock: None,
            pcm_revision: 7,
            pcm_uploaded_revision: None,
        };

        assert_eq!(buffer.status_bits(), DSBSTATUS_PLAYING | DSBSTATUS_LOOPING);
        assert_eq!(SoundFormat::encoded_size(), 18);
        assert_eq!(
            buffer.caps(),
            SoundBufferCaps {
                size: 20,
                flags: 0x20,
                buffer_bytes: 4,
                unlock_transfer_rate: 0,
                play_cpu_overhead: 0,
            }
        );
        assert_eq!(
            buffer.pcm_playback_payload(true).unwrap(),
            PcmPlaybackPayload {
                revision: 7,
                sample_rate: 44_100,
                channels: 2,
                bits_per_sample: 16,
                volume: -300,
                pan: 25,
                looped: true,
                cursor: 2,
            }
        );

        buffer.flags = DSBCAPS_PRIMARYBUFFER;
        assert!(buffer.pcm_playback_payload(false).is_none());
    }

    #[test]
    fn start_playback_marks_runtime_state_without_building_payload() {
        let mut buffer = VirtualSoundBuffer {
            flags: 0,
            data: vec![1],
            memory_va: 0,
            cursor: 3,
            play_started_cursor: 0,
            play_started_tick: 0,
            playing: false,
            looping: false,
            last_play_frame: 0,
            last_stop_frame: 0,
            volume: 0,
            pan: 0,
            frequency: 8_000,
            format: SoundFormat::default_pcm(),
            last_lock: None,
            pcm_revision: 1,
            pcm_uploaded_revision: None,
        };

        buffer.start_playback(true, 12, 34);
        assert!(buffer.playing);
        assert!(buffer.looping);
        assert_eq!(buffer.play_started_cursor, 3);
        assert_eq!(buffer.play_started_tick, 12);
        assert_eq!(buffer.last_play_frame, 34);
    }

    #[test]
    fn sound_lock_region_splits_wrapped_ranges_and_entire_buffer() {
        let buffer = VirtualSoundBuffer {
            flags: 0,
            data: vec![0; 100],
            memory_va: 0x2000,
            cursor: 0,
            play_started_cursor: 0,
            play_started_tick: 0,
            playing: false,
            looping: false,
            last_play_frame: 0,
            last_stop_frame: 0,
            volume: 0,
            pan: 0,
            frequency: 1_000,
            format: SoundFormat::default_pcm(),
            last_lock: None,
            pcm_revision: 1,
            pcm_uploaded_revision: None,
        };

        let split = buffer.lock_region(90, 20, false).unwrap();
        assert_eq!(split.ptr1, 0x205a);
        assert_eq!(split.offset1, 90);
        assert_eq!(split.bytes1, 10);
        assert_eq!(split.ptr2, 0x2000);
        assert_eq!(split.offset2, 0);
        assert_eq!(split.bytes2, 10);

        let whole = buffer.lock_region(90, 0, true).unwrap();
        assert_eq!(whole.ptr1, 0x2000);
        assert_eq!(whole.bytes1, 100);
        assert_eq!(whole.ptr2, 0);
        assert_eq!(whole.bytes2, 0);
    }

    #[test]
    fn unlock_chunks_apply_only_matching_pointers_and_clear_lock() {
        let mut buffer = VirtualSoundBuffer {
            flags: 0,
            data: vec![0; 8],
            memory_va: 0x3000,
            cursor: 0,
            play_started_cursor: 0,
            play_started_tick: 0,
            playing: false,
            looping: false,
            last_play_frame: 0,
            last_stop_frame: 0,
            volume: 0,
            pan: 0,
            frequency: 1_000,
            format: SoundFormat::default_pcm(),
            last_lock: None,
            pcm_revision: 1,
            pcm_uploaded_revision: Some(1),
        };
        let lock = buffer.lock_region(6, 4, false).unwrap();
        buffer.last_lock = Some(lock);

        buffer.apply_unlock_chunks(lock, lock.ptr1, &[1, 2], lock.ptr2 + 4, &[9, 9]);
        assert_eq!(buffer.data, vec![0, 0, 0, 0, 0, 0, 1, 2]);
        assert!(buffer.last_lock.is_none());
        assert_eq!(buffer.pcm_revision, 2);
        assert_eq!(buffer.pcm_uploaded_revision, None);
    }

    #[test]
    fn midi_stream_timing_tracks_tempo_changes_and_scheduled_times() {
        let events = [
            MidiStreamEvent {
                delta_ticks: 120,
                event: 0x0060_3c90,
            },
            MidiStreamEvent {
                delta_ticks: 0,
                event: 0x0100_0000 | 250_000,
            },
            MidiStreamEvent {
                delta_ticks: 120,
                event: 0x0060_4090,
            },
        ];

        let timing = MidiStreamHeaderTiming::from_events(&events, 36, 120, 500_000);
        assert_eq!(timing.duration_ms, 750);
        assert_eq!(timing.playback_duration_ms, 750);
        assert_eq!(timing.ending_tempo, 250_000);
        assert_eq!(timing.byte_len, 36);
        assert_eq!(timing.event_count, 3);
        assert_eq!(timing.tick_span, 240);

        let scheduled = scheduled_midi_stream_events(&events, 100, 120, 500_000);
        assert_eq!(scheduled.len(), 3);
        assert_eq!(scheduled[0].tick, 120);
        assert_eq!(scheduled[0].stream_time_ms, 600);
        assert_eq!(scheduled[1].tick, 120);
        assert_eq!(scheduled[1].stream_time_ms, 600);
        assert_eq!(scheduled[2].tick, 240);
        assert_eq!(scheduled[2].stream_time_ms, 850);
    }

    #[test]
    fn midi_stream_empty_timing_uses_legacy_completion_delay() {
        let timing = MidiStreamHeaderTiming::from_events(&[], 0, 0, 5_000_000);
        assert_eq!(timing.duration_ms, 1_200);
        assert_eq!(timing.playback_duration_ms, 1_200);
        assert_eq!(timing.ending_tempo, 2_000_000);
        assert_eq!(timing.event_count, 0);
        assert_eq!(timing.tick_span, 0);
    }

    #[derive(Clone, Copy)]
    enum FakeMidiRead {
        Value(u32),
        Error,
    }

    #[derive(Default)]
    struct FakeMidiMemory(std::collections::BTreeMap<u32, FakeMidiRead>);

    impl FakeMidiMemory {
        fn with(mut self, va: u32, value: u32) -> Self {
            self.0.insert(va, FakeMidiRead::Value(value));
            self
        }

        fn with_error(mut self, va: u32) -> Self {
            self.0.insert(va, FakeMidiRead::Error);
            self
        }
    }

    impl MidiHeaderMemoryReader for FakeMidiMemory {
        fn read_midi_u32(&self, va: u32) -> crate::Result<u32> {
            match self.0.get(&va).copied() {
                Some(FakeMidiRead::Value(value)) => Ok(value),
                Some(FakeMidiRead::Error) => Err(crate::PeError::Format("bad read".to_string())),
                None => Err(crate::PeError::Format(format!("missing 0x{va:08X}"))),
            }
        }
    }

    #[test]
    fn reads_midi_stream_events_from_header_memory() {
        let header = 0x1000;
        let data = 0x2000;
        let memory = FakeMidiMemory::default()
            .with(header + MIDIHDR_DATA_OFFSET, data)
            .with(header + MIDIHDR_BUFFER_LENGTH_OFFSET, 24)
            .with(header + MIDIHDR_BYTES_RECORDED_OFFSET, 12)
            .with(data, 48)
            .with(data + 8, 0x007f_3c90);

        let parsed = read_midi_stream_header_events(&memory, header, true)
            .unwrap()
            .unwrap();
        assert_eq!(parsed.byte_len, 12);
        assert_eq!(
            parsed.events,
            vec![MidiStreamEvent {
                delta_ticks: 48,
                event: 0x007f_3c90
            }]
        );
    }

    #[test]
    fn midi_stream_event_reader_can_stop_softly_or_return_strict_errors() {
        let header = 0x1000;
        let data = 0x2000;
        let memory = FakeMidiMemory::default()
            .with(header + MIDIHDR_DATA_OFFSET, data)
            .with(header + MIDIHDR_BUFFER_LENGTH_OFFSET, 12)
            .with(header + MIDIHDR_BYTES_RECORDED_OFFSET, 12)
            .with(data, 48)
            .with_error(data + 8);

        let soft = read_midi_stream_header_events(&memory, header, false)
            .unwrap()
            .unwrap();
        assert!(soft.events.is_empty());
        assert!(read_midi_stream_header_events(&memory, header, true).is_err());
    }

    #[test]
    fn midi_sink_event_packs_records_and_debug_descriptions() {
        let short = MidiSinkEvent::short(10, 0x90, 0x3c, 0x7f);
        assert_eq!(
            short.record(),
            Some(MidiSinkRecord {
                marker: 0,
                event: 0x007f_3c90,
            })
        );
        assert_eq!(
            short.written_detail(4, 0x1234),
            "wrote MIDIEVENT short delta=4 at 0x00001234 status=0x90"
        );
        assert_eq!(
            short.capture_detail(),
            "midi event tick=10 status=0x90 data=0x3C,0x7F"
        );

        let tempo = MidiSinkEvent::tempo(20, [0x07, 0xa1, 0x20]);
        assert_eq!(
            tempo.record(),
            Some(MidiSinkRecord {
                marker: 0xffff_ffff,
                event: 0x0100_0000 | 500_000,
            })
        );
        assert_eq!(
            tempo.capture_detail(),
            "midi tempo tick=20 us_per_quarter=500000"
        );

        let ignored = MidiSinkEvent::ignored(30, 0xff);
        assert_eq!(ignored.record(), None);
        assert_eq!(
            ignored.capture_detail(),
            "midi event ignored tick=30 status=0xFF"
        );
    }

    #[test]
    fn midi_stream_block_allocation_plans_alignment_and_block_reuse() {
        let reuse = plan_midi_stream_block_allocation(0x1000, 0, 16, 16, 5, 9);
        assert_eq!(reuse.aligned_byte_len, 8);
        assert_eq!(reuse.aligned_required_len, 12);
        assert!(!reuse.needs_new_block);

        let no_tail = plan_midi_stream_block_allocation(0, 0, 16, 16, 4, 4);
        assert!(no_tail.needs_new_block);

        let stopped_tail = plan_midi_stream_block_allocation(0x1000, 0x1000, 16, 16, 4, 4);
        assert!(stopped_tail.needs_new_block);

        let too_small = plan_midi_stream_block_allocation(0x1000, 0, 7, 16, 8, 4);
        assert!(too_small.needs_new_block);
    }

    #[test]
    fn midi_stream_due_index_uses_wrapping_tick_comparison() {
        let stream = VirtualMidiStream {
            callback: 0,
            instance: 0,
            flags: 0,
            tempo: 500_000,
            division: 120,
            pending: vec![MidiStreamCompletion {
                header: 0x1000,
                due_tick: 0xffff_fffe,
                queued_frame: 0,
                duration_ms: 10,
                playback_duration_ms: 10,
                byte_len: 12,
                event_count: 1,
                tick_span: 1,
            }],
            queued_until_ms: 0,
            last_out_frame: 0,
            last_done_frame: 0,
        };

        assert_eq!(stream.due_pending_index(0xffff_fffd), None);
        assert_eq!(stream.due_pending_index(0xffff_fffe), Some(0));
        assert_eq!(stream.due_pending_index(1), Some(0));
    }
}
