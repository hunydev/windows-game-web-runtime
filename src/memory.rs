use crate::{PeError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryOffset {
    Image(usize),
    Stack(usize),
    Scratch(usize),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MemoryMap {
    pub image_base: u32,
    pub size_of_image: u32,
    pub stack_base: u32,
    pub stack_size: u32,
    pub scratch_base: u32,
    pub scratch_size: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct VirtualMemory {
    image_base: u32,
    size_of_image: u32,
    image: Vec<u8>,
    stack_base: u32,
    stack_size: u32,
    stack: Vec<u8>,
    scratch_base: u32,
    scratch_size: u32,
    scratch: Vec<u8>,
}

impl VirtualMemory {
    pub(crate) fn new(
        image_base: u32,
        size_of_image: u32,
        stack_base: u32,
        stack_size: u32,
        scratch_base: u32,
        scratch_size: u32,
    ) -> Self {
        Self {
            image_base,
            size_of_image,
            image: vec![0; size_of_image as usize],
            stack_base,
            stack_size,
            stack: vec![0; stack_size as usize],
            scratch_base,
            scratch_size,
            scratch: vec![0; scratch_size as usize],
        }
    }

    pub(crate) fn image_len(&self) -> usize {
        self.image.len()
    }

    pub(crate) fn recovery_region_slices(
        &self,
        scratch_len: usize,
    ) -> Result<(&[u8], &[u8], &[u8])> {
        if scratch_len > self.scratch.len() {
            return Err(PeError::Format(format!(
                "portable recovery scratch length exceeds runtime memory: {scratch_len} > {}",
                self.scratch.len()
            )));
        }
        Ok((&self.image, &self.stack, &self.scratch[..scratch_len]))
    }

    pub(crate) fn restore_regions_from_scratch_prefix(
        &mut self,
        image: Vec<u8>,
        stack: Vec<u8>,
        scratch_prefix: Vec<u8>,
    ) -> Result<()> {
        if image.len() != self.image.len()
            || stack.len() != self.stack.len()
            || scratch_prefix.len() > self.scratch.len()
        {
            return Err(PeError::Format(format!(
                "portable recovery memory layout mismatch: image {} != {}, stack {} != {}, scratch prefix {} > {}",
                image.len(),
                self.image.len(),
                stack.len(),
                self.stack.len(),
                scratch_prefix.len(),
                self.scratch.len(),
            )));
        }
        self.image = image;
        self.stack = stack;
        self.scratch.fill(0);
        self.scratch[..scratch_prefix.len()].copy_from_slice(&scratch_prefix);
        Ok(())
    }

    pub(crate) fn contains_va(&self, va: u32) -> bool {
        self.offset_for_read(va, 1).is_ok()
    }

    pub(crate) fn stack_contains(&self, va: u32) -> bool {
        va >= self.stack_base && va < self.stack_base.saturating_add(self.stack_size)
    }

    pub(crate) fn image_mut(&mut self) -> &mut [u8] {
        &mut self.image
    }

    pub(crate) fn stack_base(&self) -> u32 {
        self.stack_base
    }

    pub(crate) fn stack_size(&self) -> u32 {
        self.stack_size
    }

    pub(crate) fn scratch_base(&self) -> u32 {
        self.scratch_base
    }

    pub(crate) fn scratch_size(&self) -> u32 {
        self.scratch_size
    }

    pub(crate) fn read_u8_va(&self, va: u32) -> Result<u8> {
        let off = self.offset_for_read(va, 1)?;
        match off {
            MemoryOffset::Image(off) => Ok(self.image[off]),
            MemoryOffset::Stack(off) => Ok(self.stack[off]),
            MemoryOffset::Scratch(off) => Ok(self.scratch[off]),
        }
    }

    pub(crate) fn read_u16_va(&self, va: u32) -> Result<u16> {
        let raw = self.read_bytes_va(va, 2)?;
        Ok(u16::from_le_bytes([raw[0], raw[1]]))
    }

    pub(crate) fn read_u32_va(&self, va: u32) -> Result<u32> {
        let raw = self.read_bytes_va(va, 4)?;
        Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
    }

    pub(crate) fn read_bytes_va(&self, va: u32, len: usize) -> Result<Vec<u8>> {
        let off = self.offset_for_read(va, len)?;
        match off {
            MemoryOffset::Image(off) => Ok(self.image[off..off + len].to_vec()),
            MemoryOffset::Stack(off) => Ok(self.stack[off..off + len].to_vec()),
            MemoryOffset::Scratch(off) => Ok(self.scratch[off..off + len].to_vec()),
        }
    }

    pub(crate) fn read_slice_va(&self, va: u32, len: usize) -> Result<&[u8]> {
        let off = self.offset_for_read(va, len)?;
        match off {
            MemoryOffset::Image(off) => Ok(&self.image[off..off + len]),
            MemoryOffset::Stack(off) => Ok(&self.stack[off..off + len]),
            MemoryOffset::Scratch(off) => Ok(&self.scratch[off..off + len]),
        }
    }

    pub(crate) fn read_c_string_va(&self, va: u32, max_len: usize) -> Result<String> {
        let mut bytes = Vec::new();
        for i in 0..max_len {
            let byte = self.read_u8_va(va + i as u32)?;
            if byte == 0 {
                return Ok(String::from_utf8_lossy(&bytes).to_string());
            }
            bytes.push(byte);
        }
        Err(PeError::Format(format!(
            "unterminated string at VA 0x{va:08X}"
        )))
    }

    pub(crate) fn write_u8_va(&mut self, va: u32, value: u8) -> Result<()> {
        let off = self.offset_for_write(va, 1)?;
        match off {
            MemoryOffset::Image(off) => self.image[off] = value,
            MemoryOffset::Stack(off) => self.stack[off] = value,
            MemoryOffset::Scratch(off) => self.scratch[off] = value,
        }
        Ok(())
    }

    pub(crate) fn write_u32_va(&mut self, va: u32, value: u32) -> Result<()> {
        self.write_bytes_va(va, &value.to_le_bytes())
    }

    pub(crate) fn write_bytes_va(&mut self, va: u32, bytes: &[u8]) -> Result<()> {
        let off = self.offset_for_write(va, bytes.len())?;
        match off {
            MemoryOffset::Image(off) => {
                self.image[off..off + bytes.len()].copy_from_slice(bytes);
            }
            MemoryOffset::Stack(off) => {
                self.stack[off..off + bytes.len()].copy_from_slice(bytes);
            }
            MemoryOffset::Scratch(off) => {
                self.scratch[off..off + bytes.len()].copy_from_slice(bytes);
            }
        }
        Ok(())
    }

    fn offset_for_read(&self, va: u32, len: usize) -> Result<MemoryOffset> {
        self.offset_for(va, len)
    }

    fn offset_for_write(&self, va: u32, len: usize) -> Result<MemoryOffset> {
        self.offset_for(va, len)
    }

    fn offset_for(&self, va: u32, len: usize) -> Result<MemoryOffset> {
        self.memory_map().offset_for(va, len)
    }

    fn memory_map(&self) -> MemoryMap {
        MemoryMap {
            image_base: self.image_base,
            size_of_image: self.size_of_image,
            stack_base: self.stack_base,
            stack_size: self.stack_size,
            scratch_base: self.scratch_base,
            scratch_size: self.scratch_size,
        }
    }
}

impl MemoryMap {
    pub(crate) fn offset_for(self, va: u32, len: usize) -> Result<MemoryOffset> {
        let len = len as u32;
        if va >= self.image_base {
            let off = va - self.image_base;
            if off <= self.size_of_image && off.saturating_add(len) <= self.size_of_image {
                return Ok(MemoryOffset::Image(off as usize));
            }
        }

        let stack_end = self.stack_base.saturating_add(self.stack_size);
        if va >= self.stack_base && va.saturating_add(len) <= stack_end {
            return Ok(MemoryOffset::Stack((va - self.stack_base) as usize));
        }

        let scratch_end = self.scratch_base.saturating_add(self.scratch_size);
        if va >= self.scratch_base && va.saturating_add(len) <= scratch_end {
            return Ok(MemoryOffset::Scratch((va - self.scratch_base) as usize));
        }

        Err(PeError::Format(format!(
            "virtual address 0x{va:08X} is not mapped"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map() -> MemoryMap {
        MemoryMap {
            image_base: 0x0040_0000,
            size_of_image: 0x2000,
            stack_base: 0x0012_0000,
            stack_size: 0x1000,
            scratch_base: 0x1000_0000,
            scratch_size: 0x1000,
        }
    }

    #[test]
    fn resolves_image_stack_and_scratch_offsets() {
        assert_eq!(
            map().offset_for(0x0040_0010, 4).unwrap(),
            MemoryOffset::Image(0x10)
        );
        assert_eq!(
            map().offset_for(0x0012_0010, 4).unwrap(),
            MemoryOffset::Stack(0x10)
        );
        assert_eq!(
            map().offset_for(0x1000_0010, 4).unwrap(),
            MemoryOffset::Scratch(0x10)
        );
    }

    #[test]
    fn rejects_ranges_crossing_region_end() {
        assert!(map().offset_for(0x0040_1fff, 2).is_err());
        assert!(map().offset_for(0x0012_0fff, 2).is_err());
        assert!(map().offset_for(0x1000_0fff, 2).is_err());
    }

    #[test]
    fn preserves_zero_length_end_offset_behavior() {
        assert_eq!(
            map().offset_for(0x0040_2000, 0).unwrap(),
            MemoryOffset::Image(0x2000)
        );
    }

    #[test]
    fn virtual_memory_reads_and_writes_all_regions() {
        let mut memory = VirtualMemory::new(
            0x0040_0000,
            0x2000,
            0x0012_0000,
            0x1000,
            0x1000_0000,
            0x1000,
        );

        memory.write_u32_va(0x0040_0004, 0x1122_3344).unwrap();
        memory.write_bytes_va(0x0012_0010, b"ABCD").unwrap();
        memory.write_u8_va(0x1000_0020, 0x7f).unwrap();

        assert_eq!(memory.read_u32_va(0x0040_0004).unwrap(), 0x1122_3344);
        assert_eq!(memory.read_u16_va(0x0040_0004).unwrap(), 0x3344);
        assert_eq!(memory.read_bytes_va(0x0012_0010, 4).unwrap(), b"ABCD");
        assert_eq!(memory.read_slice_va(0x0012_0011, 2).unwrap(), b"BC");
        assert_eq!(memory.read_u8_va(0x1000_0020).unwrap(), 0x7f);
    }

    #[test]
    fn virtual_memory_reads_c_strings_and_rejects_unterminated_strings() {
        let mut memory = VirtualMemory::new(
            0x0040_0000,
            0x2000,
            0x0012_0000,
            0x1000,
            0x1000_0000,
            0x1000,
        );
        memory
            .write_bytes_va(0x1000_0100, b"SaveData\0tail")
            .unwrap();
        memory.write_bytes_va(0x1000_0200, b"NOZERO").unwrap();

        assert_eq!(
            memory.read_c_string_va(0x1000_0100, 32).unwrap(),
            "SaveData"
        );
        assert!(memory.read_c_string_va(0x1000_0200, 6).is_err());
    }
}
