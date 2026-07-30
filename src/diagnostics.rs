use serde::Serialize;

use crate::{FRAME_ADVANCE_MEMORY_DIRTY, FRAME_ADVANCE_PRIMARY_DIRTY, RuntimeStopReason};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RuntimeStopTriage {
    pub code: i32,
    pub category: &'static str,
    pub wait_kind: Option<&'static str>,
    pub fatal: bool,
    pub frame_advanced: bool,
    pub needs_break_export: bool,
}

pub fn runtime_stop_code(reason: &RuntimeStopReason) -> i32 {
    match reason {
        RuntimeStopReason::StepBudget => 0,
        RuntimeStopReason::FrameAdvanced { source } => match *source {
            FRAME_ADVANCE_PRIMARY_DIRTY | FRAME_ADVANCE_MEMORY_DIRTY => 6,
            _ => 1,
        },
        RuntimeStopReason::MessageWait { .. } => 5,
        RuntimeStopReason::ImportThunk { .. } => 2,
        RuntimeStopReason::UnsupportedOpcode(_) => 3,
        RuntimeStopReason::UnsupportedApi(_) => 4,
    }
}

pub fn classify_runtime_stop(reason: &RuntimeStopReason) -> RuntimeStopTriage {
    let code = runtime_stop_code(reason);
    match reason {
        RuntimeStopReason::StepBudget => RuntimeStopTriage {
            code,
            category: "step_budget",
            wait_kind: Some("cpu_step_budget"),
            fatal: false,
            frame_advanced: false,
            needs_break_export: true,
        },
        RuntimeStopReason::FrameAdvanced { source } => RuntimeStopTriage {
            code,
            category: if is_dirty_frame_source(*source) {
                "draw_wait"
            } else {
                "frame_advanced"
            },
            wait_kind: frame_wait_kind(*source),
            fatal: false,
            frame_advanced: true,
            needs_break_export: false,
        },
        RuntimeStopReason::MessageWait { .. } => RuntimeStopTriage {
            code,
            category: "message_wait",
            wait_kind: Some("window_message_queue"),
            fatal: false,
            frame_advanced: false,
            needs_break_export: true,
        },
        RuntimeStopReason::ImportThunk { .. } => RuntimeStopTriage {
            code,
            category: "import_thunk",
            wait_kind: None,
            fatal: false,
            frame_advanced: false,
            needs_break_export: false,
        },
        RuntimeStopReason::UnsupportedOpcode(_) => RuntimeStopTriage {
            code,
            category: "unsupported_opcode",
            wait_kind: None,
            fatal: true,
            frame_advanced: false,
            needs_break_export: true,
        },
        RuntimeStopReason::UnsupportedApi(_) => RuntimeStopTriage {
            code,
            category: "unsupported_api",
            wait_kind: None,
            fatal: true,
            frame_advanced: false,
            needs_break_export: true,
        },
    }
}

fn is_dirty_frame_source(source: u8) -> bool {
    matches!(
        source,
        FRAME_ADVANCE_PRIMARY_DIRTY | FRAME_ADVANCE_MEMORY_DIRTY
    )
}

fn frame_wait_kind(source: u8) -> Option<&'static str> {
    match source {
        FRAME_ADVANCE_PRIMARY_DIRTY => Some("primary_surface_dirty"),
        FRAME_ADVANCE_MEMORY_DIRTY => Some("display_memory_dirty"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FRAME_ADVANCE_FLIP, RuntimeStopReason, UnsupportedApi, UnsupportedOpcode};

    #[test]
    fn classifies_step_budget_as_break_worthy_wait() {
        let triage = classify_runtime_stop(&RuntimeStopReason::StepBudget);
        assert_eq!(triage.code, 0);
        assert_eq!(triage.category, "step_budget");
        assert_eq!(triage.wait_kind, Some("cpu_step_budget"));
        assert!(triage.needs_break_export);
        assert!(!triage.fatal);
    }

    #[test]
    fn classifies_dirty_frame_separately_from_flip() {
        let dirty = classify_runtime_stop(&RuntimeStopReason::FrameAdvanced {
            source: FRAME_ADVANCE_PRIMARY_DIRTY,
        });
        assert_eq!(dirty.code, 6);
        assert_eq!(dirty.category, "draw_wait");
        assert_eq!(dirty.wait_kind, Some("primary_surface_dirty"));

        let flip = classify_runtime_stop(&RuntimeStopReason::FrameAdvanced {
            source: FRAME_ADVANCE_FLIP,
        });
        assert_eq!(flip.code, 1);
        assert_eq!(flip.category, "frame_advanced");
        assert_eq!(flip.wait_kind, None);
    }

    #[test]
    fn classifies_message_wait() {
        let triage = classify_runtime_stop(&RuntimeStopReason::MessageWait {
            step: 3,
            eip: 0x0040_1000,
            tick_count: 49,
        });
        assert_eq!(triage.code, 5);
        assert_eq!(triage.category, "message_wait");
        assert_eq!(triage.wait_kind, Some("window_message_queue"));
        assert!(triage.needs_break_export);
    }

    #[test]
    fn classifies_unsupported_opcode_as_fatal_break_export() {
        let triage =
            classify_runtime_stop(&RuntimeStopReason::UnsupportedOpcode(UnsupportedOpcode {
                step: 90,
                eip: 0x0043_758A,
                bytes: "64 A3".to_string(),
                reason: "unsupported opcode after fs prefix 0xA3".to_string(),
                registers: crate::CpuState {
                    eax: 0,
                    ebx: 0,
                    ecx: 0,
                    edx: 0,
                    esi: 0,
                    edi: 0,
                    ebp: 0,
                    esp: 0,
                    eip: 0x0043_758A,
                    eflags: 0x202,
                    fs0: 0,
                },
            }));

        assert_eq!(triage.code, 3);
        assert_eq!(triage.category, "unsupported_opcode");
        assert!(triage.fatal);
        assert!(triage.needs_break_export);
        assert!(!triage.frame_advanced);
    }

    #[test]
    fn classifies_unsupported_api_as_fatal_break_export() {
        let triage = classify_runtime_stop(&RuntimeStopReason::UnsupportedApi(UnsupportedApi {
            step: 4,
            eip: 0x0040_2000,
            dll: "KERNEL32.dll".to_string(),
            name: "UnhandledApi".to_string(),
            registers: crate::CpuState {
                eax: 0,
                ebx: 0,
                ecx: 0,
                edx: 0,
                esi: 0,
                edi: 0,
                ebp: 0,
                esp: 0,
                eip: 0x0040_2000,
                eflags: 0x202,
                fs0: 0,
            },
        }));

        assert_eq!(triage.code, 4);
        assert_eq!(triage.category, "unsupported_api");
        assert!(triage.fatal);
        assert!(triage.needs_break_export);
        assert!(!triage.frame_advanced);
    }
}
