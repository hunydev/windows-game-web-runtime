use serde::{Deserialize, Serialize};

use crate::{PeError, Result};

pub(crate) const FLAG_CF: u32 = 0x0000_0001;
pub(crate) const FLAG_PF: u32 = 0x0000_0004;
pub(crate) const FLAG_ZF: u32 = 0x0000_0040;
pub(crate) const FLAG_SF: u32 = 0x0000_0080;
pub(crate) const FLAG_DF: u32 = 0x0000_0400;
pub(crate) const FLAG_OF: u32 = 0x0000_0800;

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub struct CpuState {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
    pub esi: u32,
    pub edi: u32,
    pub ebp: u32,
    pub esp: u32,
    pub eip: u32,
    pub eflags: u32,
    pub fs0: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Reg32 {
    Eax,
    Ecx,
    Edx,
    Ebx,
    Esp,
    Ebp,
    Esi,
    Edi,
}

impl Reg32 {
    pub(crate) fn from_bits(bits: u8) -> Result<Self> {
        match bits {
            0 => Ok(Self::Eax),
            1 => Ok(Self::Ecx),
            2 => Ok(Self::Edx),
            3 => Ok(Self::Ebx),
            4 => Ok(Self::Esp),
            5 => Ok(Self::Ebp),
            6 => Ok(Self::Esi),
            7 => Ok(Self::Edi),
            _ => Err(PeError::Format(format!(
                "invalid 32-bit register encoding {bits}"
            ))),
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Eax => "eax",
            Self::Ecx => "ecx",
            Self::Edx => "edx",
            Self::Ebx => "ebx",
            Self::Esp => "esp",
            Self::Ebp => "ebp",
            Self::Esi => "esi",
            Self::Edi => "edi",
        }
    }
}

pub(crate) fn reg8_name(bits: u8) -> Result<&'static str> {
    match bits {
        0 => Ok("al"),
        1 => Ok("cl"),
        2 => Ok("dl"),
        3 => Ok("bl"),
        4 => Ok("ah"),
        5 => Ok("ch"),
        6 => Ok("dh"),
        7 => Ok("bh"),
        _ => Err(PeError::Format(format!(
            "invalid 8-bit register encoding {bits}"
        ))),
    }
}

pub(crate) fn reg16_name(bits: u8) -> Result<&'static str> {
    match bits {
        0 => Ok("ax"),
        1 => Ok("cx"),
        2 => Ok("dx"),
        3 => Ok("bx"),
        4 => Ok("sp"),
        5 => Ok("bp"),
        6 => Ok("si"),
        7 => Ok("di"),
        _ => Err(PeError::Format(format!(
            "invalid 16-bit register encoding {bits}"
        ))),
    }
}

pub(crate) fn format_registers(cpu: &CpuState) -> String {
    format!(
        "eax=0x{:08X} ebx=0x{:08X} ecx=0x{:08X} edx=0x{:08X} esi=0x{:08X} edi=0x{:08X} ebp=0x{:08X} esp=0x{:08X} eip=0x{:08X} eflags=0x{:08X} fs0=0x{:08X}",
        cpu.eax,
        cpu.ebx,
        cpu.ecx,
        cpu.edx,
        cpu.esi,
        cpu.edi,
        cpu.ebp,
        cpu.esp,
        cpu.eip,
        cpu.eflags,
        cpu.fs0
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_name_helpers_match_x86_encoding_order() {
        assert_eq!(Reg32::from_bits(0).unwrap().name(), "eax");
        assert_eq!(Reg32::from_bits(7).unwrap().name(), "edi");
        assert_eq!(reg16_name(4).unwrap(), "sp");
        assert_eq!(reg8_name(4).unwrap(), "ah");
        assert!(Reg32::from_bits(8).is_err());
        assert!(reg16_name(8).is_err());
        assert!(reg8_name(8).is_err());
    }

    #[test]
    fn register_formatter_keeps_trace_order() {
        let cpu = CpuState {
            eax: 1,
            ebx: 2,
            ecx: 3,
            edx: 4,
            esi: 5,
            edi: 6,
            ebp: 7,
            esp: 8,
            eip: 9,
            eflags: 0x202,
            fs0: 0x1000,
        };
        assert_eq!(
            format_registers(&cpu),
            "eax=0x00000001 ebx=0x00000002 ecx=0x00000003 edx=0x00000004 esi=0x00000005 edi=0x00000006 ebp=0x00000007 esp=0x00000008 eip=0x00000009 eflags=0x00000202 fs0=0x00001000"
        );
    }
}
