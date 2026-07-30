use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct VirtualFile {
    pub(crate) path: String,
    pub(crate) data: Vec<u8>,
    pub(crate) cursor: usize,
    pub(crate) writable: bool,
}

impl VirtualFile {
    pub(crate) fn new(path: impl Into<String>, data: Vec<u8>, writable: bool) -> Self {
        Self {
            path: path.into(),
            data,
            cursor: 0,
            writable,
        }
    }

    pub(crate) fn with_cursor(
        path: impl Into<String>,
        data: Vec<u8>,
        cursor: usize,
        writable: bool,
    ) -> Self {
        Self {
            path: path.into(),
            data,
            cursor,
            writable,
        }
    }

    pub(crate) fn size_u32(&self) -> u32 {
        self.data.len().min(u32::MAX as usize) as u32
    }

    pub(crate) fn read_chunk(&mut self, requested: usize) -> Vec<u8> {
        let remaining = self.data.len().saturating_sub(self.cursor);
        let count = requested.min(remaining);
        let chunk = self.data[self.cursor..self.cursor + count].to_vec();
        self.cursor += count;
        chunk
    }

    pub(crate) fn write_chunk(&mut self, bytes: &[u8]) -> usize {
        if self.cursor > self.data.len() {
            self.data.resize(self.cursor, 0);
        }
        let end = self.cursor.saturating_add(bytes.len());
        if end > self.data.len() {
            self.data.resize(end, 0);
        }
        self.data[self.cursor..end].copy_from_slice(bytes);
        self.cursor = end;
        bytes.len()
    }

    pub(crate) fn seek(&mut self, distance: i32, method: u32) -> u32 {
        let base = match method {
            0 => 0i64,
            1 => self.cursor as i64,
            2 => self.data.len() as i64,
            _ => self.cursor as i64,
        };
        let next = (base + distance as i64).max(0) as usize;
        self.cursor = next;
        self.cursor.min(u32::MAX as usize) as u32
    }
}

pub(crate) fn canonical_virtual_file_path(requested: &str) -> String {
    requested
        .trim_start_matches("virtual:")
        .replace('/', "\\")
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_virtual_file_path_normalizes_prefix_slashes_and_case() {
        assert_eq!(
            canonical_virtual_file_path("virtual:SAVE/ATOO/FILE.DAT"),
            "save\\atoo\\file.dat"
        );
    }

    #[test]
    fn read_chunk_advances_cursor_and_clamps_to_available_data() {
        let mut file = VirtualFile::new("virtual:test", b"abcdef".to_vec(), false);

        assert_eq!(file.read_chunk(2), b"ab");
        assert_eq!(file.cursor, 2);
        assert_eq!(file.read_chunk(99), b"cdef");
        assert_eq!(file.cursor, 6);
        assert!(file.read_chunk(1).is_empty());
        assert_eq!(file.cursor, 6);
    }

    #[test]
    fn write_chunk_extends_sparse_regions_and_advances_cursor() {
        let mut file = VirtualFile::with_cursor("virtual:test", b"abc".to_vec(), 5, true);

        assert_eq!(file.write_chunk(b"xy"), 2);
        assert_eq!(file.data, b"abc\0\0xy");
        assert_eq!(file.cursor, 7);
    }

    #[test]
    fn seek_matches_win32_file_pointer_origins_used_by_runtime() {
        let mut file = VirtualFile::new("virtual:test", b"abcdef".to_vec(), true);

        assert_eq!(file.seek(3, 0), 3);
        assert_eq!(file.seek(-1, 1), 2);
        assert_eq!(file.seek(-2, 2), 4);
        assert_eq!(file.seek(-99, 1), 0);
    }
}
