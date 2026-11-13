use crate::{FrameRect, PeError, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct VirtualDc {
    pub(crate) surface: Option<u32>,
    pub(crate) text_color: u32,
    pub(crate) bk_mode: u32,
    pub(crate) font: Option<u32>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub(crate) struct VirtualFont {
    pub(crate) height: i32,
    pub(crate) width: i32,
    pub(crate) weight: u32,
}

const DEFAULT_FONT_PIXEL_HEIGHT: u32 = 16;

impl VirtualFont {
    pub(crate) fn default_text() -> Self {
        Self {
            height: DEFAULT_FONT_PIXEL_HEIGHT as i32,
            width: 8,
            weight: 400,
        }
    }

    pub(crate) fn pixel_height(self) -> u32 {
        // GDI treats lfHeight == 0 as "use the font mapper's default height"
        // rather than a 1px font; legacy callers rely on the resulting
        // TEXTMETRIC height for line spacing and cursor placement.
        if self.height == 0 {
            return DEFAULT_FONT_PIXEL_HEIGHT;
        }
        self.height.unsigned_abs().clamp(1, 96)
    }

    pub(crate) fn pixel_width(self) -> u32 {
        let width = self.width.unsigned_abs();
        if width == 0 {
            (self.pixel_height() / 2).max(1)
        } else {
            width.clamp(1, 64)
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct VirtualTextDraw {
    pub(crate) frame_counter: u64,
    pub(crate) surface: u32,
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) colorref: u32,
    pub(crate) font_height: u32,
    pub(crate) font_width: u32,
    pub(crate) font_weight: u32,
    pub(crate) bytes: Vec<u8>,
}

impl VirtualTextDraw {
    pub(crate) fn font(&self) -> VirtualFont {
        VirtualFont {
            height: self.font_height as i32,
            width: self.font_width as i32,
            weight: self.font_weight,
        }
    }

    pub(crate) fn origin_in_rect(&self, rect: SurfaceRect) -> bool {
        self.x >= rect.left as i32
            && self.y >= rect.top as i32
            && self.x < rect.right as i32
            && self.y < rect.bottom as i32
    }

    pub(crate) fn covered_by_rect(&self, rect: SurfaceRect) -> bool {
        let bounds = self.bounds();
        rect.left <= bounds.left
            && rect.top <= bounds.top
            && rect.right >= bounds.right
            && rect.bottom >= bounds.bottom
    }

    pub(crate) fn intersects_rect(&self, rect: SurfaceRect) -> bool {
        let bounds = self.bounds();
        bounds.left < rect.right
            && bounds.right > rect.left
            && bounds.top < rect.bottom
            && bounds.bottom > rect.top
    }

    pub(crate) fn bounds(&self) -> SurfaceRect {
        let (leading_width, visible_width) = text_draw_visible_width(&self.bytes, self.font_width);
        let left_i64 = self.x as i64 + leading_width as i64;
        let left = left_i64.max(0) as u32;
        let top = self.y.max(0) as u32;
        SurfaceRect {
            left,
            top,
            right: left.saturating_add(visible_width),
            bottom: top.saturating_add(self.font_height.max(1)),
        }
    }
}

pub(crate) fn text_draw_visible_width(bytes: &[u8], unit_width: u32) -> (u32, u32) {
    let unit_width = unit_width.max(1);
    let total_width = (bytes.len() as u32).saturating_mul(unit_width);
    let mut start = 0usize;
    let mut leading_width = 0u32;
    while start < bytes.len() {
        if bytes[start] == 0 || bytes[start] == b' ' {
            leading_width = leading_width.saturating_add(unit_width);
            start += 1;
        } else if start + 1 < bytes.len() && bytes[start] == 0xA1 && bytes[start + 1] == 0xA1 {
            leading_width = leading_width.saturating_add(unit_width.saturating_mul(2));
            start += 2;
        } else {
            break;
        }
    }

    let mut end = bytes.len();
    let mut trailing_width = 0u32;
    while end > start {
        if bytes[end - 1] == 0 || bytes[end - 1] == b' ' {
            trailing_width = trailing_width.saturating_add(unit_width);
            end -= 1;
        } else if end >= 2 && bytes[end - 2] == 0xA1 && bytes[end - 1] == 0xA1 {
            trailing_width = trailing_width.saturating_add(unit_width.saturating_mul(2));
            end -= 2;
        } else {
            break;
        }
    }

    let trimmed = leading_width
        .saturating_add(trailing_width)
        .min(total_width);
    (
        leading_width.min(total_width),
        total_width.saturating_sub(trimmed),
    )
}

pub(crate) fn system_palette_entries() -> Vec<PaletteEntry> {
    let mut entries = default_palette_entries();
    entries[15] = PaletteEntry {
        red: 255,
        green: 255,
        blue: 255,
    };
    entries[50] = PaletteEntry {
        red: 255,
        green: 140,
        blue: 239,
    };
    entries[52] = PaletteEntry {
        red: 255,
        green: 140,
        blue: 239,
    };
    entries[63] = PaletteEntry {
        red: 255,
        green: 255,
        blue: 255,
    };
    entries
}

pub(crate) fn default_palette_entry(index: u32) -> PaletteEntry {
    let value = index as u8;
    PaletteEntry {
        red: ((((value >> 5) & 0x07) as u16) * 255 / 7) as u8,
        green: ((((value >> 2) & 0x07) as u16) * 255 / 7) as u8,
        blue: (((value & 0x03) as u16) * 255 / 3) as u8,
    }
}

pub(crate) fn default_palette_entries() -> Vec<PaletteEntry> {
    (0..256).map(default_palette_entry).collect()
}

pub(crate) fn effective_palette_entry(entries: &[PaletteEntry], index: usize) -> PaletteEntry {
    entries
        .get(index)
        .copied()
        .unwrap_or_else(|| default_palette_entry(index as u32))
}

pub(crate) fn palette_rgba_lookup(palette: Option<&[PaletteEntry]>) -> [[u8; 4]; 256] {
    let mut lookup = [[0u8; 4]; 256];
    for (index, pixel) in lookup.iter_mut().enumerate() {
        let entry = palette.map_or_else(
            || default_palette_entry(index as u32),
            |entries| effective_palette_entry(entries, index),
        );
        *pixel = [entry.red, entry.green, entry.blue, 255];
    }
    lookup
}

pub(crate) fn hash_palette_entries(entries: &[PaletteEntry]) -> String {
    let mut bytes = Vec::with_capacity(entries.len().saturating_mul(3));
    for entry in entries {
        bytes.push(entry.red);
        bytes.push(entry.green);
        bytes.push(entry.blue);
    }
    hash_bytes_hex(&bytes)
}

pub(crate) fn hash_bytes_hex(bytes: &[u8]) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TextRemovalMode {
    CoveredOnly,
    Intersecting,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct VirtualSurface {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bpp: u32,
    pub(crate) pitch: u32,
    pub(crate) caps: u32,
    pub(crate) memory_va: u32,
    pub(crate) desc_flags: u32,
    pub(crate) palette: Option<u32>,
    pub(crate) dirty: Option<SurfaceRect>,
    pub(crate) attached_surface: Option<u32>,
    pub(crate) source_color_key: Option<SurfaceColorKey>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct VirtualPalette {
    pub(crate) entries: Vec<PaletteEntry>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub(crate) struct SurfaceColorKey {
    pub(crate) low: u32,
    pub(crate) high: u32,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub(crate) struct PaletteEntry {
    pub(crate) red: u8,
    pub(crate) green: u8,
    pub(crate) blue: u8,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct SurfaceRect {
    pub(crate) left: u32,
    pub(crate) top: u32,
    pub(crate) right: u32,
    pub(crate) bottom: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SignedRect {
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) right: i32,
    pub(crate) bottom: i32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FastSpriteBltContext {
    pub(crate) src_surface: u32,
    pub(crate) dst_surface: u32,
    pub(crate) sprite_width: i32,
    pub(crate) sprite_height: i32,
    pub(crate) columns: i32,
    pub(crate) clip_rect: SignedRect,
    pub(crate) flags: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FastSpriteBltInfo {
    pub(crate) visible: bool,
    pub(crate) src_surface: u32,
    pub(crate) dst_surface: u32,
}

impl VirtualSurface {
    pub(crate) fn bounds(&self) -> SurfaceRect {
        SurfaceRect {
            left: 0,
            top: 0,
            right: self.width,
            bottom: self.height,
        }
    }

    pub(crate) fn pixel_len(&self) -> Result<usize> {
        self.pitch
            .checked_mul(self.height)
            .map(|value| value as usize)
            .ok_or_else(|| PeError::Format("surface pixel buffer size overflow".to_string()))
    }

    pub(crate) fn mark_dirty(&mut self, rect: SurfaceRect) {
        self.dirty = Some(match self.dirty {
            Some(existing) => existing.union(rect),
            None => rect,
        });
    }

    pub(crate) fn contains_memory_va(&self, memory_va: u32) -> bool {
        let end = self
            .memory_va
            .saturating_add(self.pitch.saturating_mul(self.height));
        memory_va >= self.memory_va && memory_va < end
    }

    pub(crate) fn memory_write_rect(&self, memory_va: u32) -> Option<SurfaceRect> {
        let offset = memory_va.checked_sub(self.memory_va)?;
        if self.pitch == 0 {
            return None;
        }
        let y = offset / self.pitch;
        if y >= self.height {
            return None;
        }
        let bytes_per_pixel = bytes_per_pixel_for_bpp(self.bpp);
        let x = (offset % self.pitch) / bytes_per_pixel;
        if x >= self.width {
            return None;
        }
        Some(SurfaceRect {
            left: x,
            top: y,
            right: x.saturating_add(1).min(self.width),
            bottom: y.saturating_add(1).min(self.height),
        })
    }

    pub(crate) fn dirty_advances_frame(&self, primary_surface_caps: u32) -> bool {
        self.caps & primary_surface_caps != 0 && self.attached_surface.is_none()
    }
}

pub(crate) fn bytes_per_pixel_for_bpp(bpp: u32) -> u32 {
    bpp.max(8).div_ceil(8).max(1)
}

impl SurfaceRect {
    pub(crate) fn normalized(self) -> Self {
        Self {
            left: self.left.min(self.right),
            top: self.top.min(self.bottom),
            right: self.right.max(self.left),
            bottom: self.bottom.max(self.top),
        }
    }

    pub(crate) fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub(crate) fn debug_label(self) -> String {
        format!("{},{},{},{}", self.left, self.top, self.right, self.bottom)
    }
}

impl SignedRect {
    pub(crate) fn to_surface_rect(self) -> SurfaceRect {
        SurfaceRect {
            left: self.left.max(0) as u32,
            top: self.top.max(0) as u32,
            right: self.right.max(0) as u32,
            bottom: self.bottom.max(0) as u32,
        }
    }
}

impl From<SurfaceRect> for FrameRect {
    fn from(value: SurfaceRect) -> Self {
        Self {
            left: value.left,
            top: value.top,
            right: value.right,
            bottom: value.bottom,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_helpers_normalize_union_and_label() {
        let rect = SurfaceRect {
            left: 20,
            top: 30,
            right: 5,
            bottom: 10,
        }
        .normalized();
        assert_eq!(
            rect,
            SurfaceRect {
                left: 5,
                top: 10,
                right: 20,
                bottom: 30,
            }
        );
        assert_eq!(
            rect.union(SurfaceRect {
                left: 0,
                top: 12,
                right: 30,
                bottom: 20,
            }),
            SurfaceRect {
                left: 0,
                top: 10,
                right: 30,
                bottom: 30,
            }
        );
        assert_eq!(rect.debug_label(), "5,10,20,30");
    }

    #[test]
    fn signed_rect_clamps_negative_values_to_surface_space() {
        assert_eq!(
            SignedRect {
                left: -5,
                top: -1,
                right: 12,
                bottom: 20,
            }
            .to_surface_rect(),
            SurfaceRect {
                left: 0,
                top: 0,
                right: 12,
                bottom: 20,
            }
        );
    }

    #[test]
    fn surface_pixel_len_detects_overflow() {
        let surface = VirtualSurface {
            width: 1,
            height: u32::MAX,
            bpp: 8,
            pitch: 2,
            caps: 0,
            memory_va: 0,
            desc_flags: 0,
            palette: None,
            dirty: None,
            attached_surface: None,
            source_color_key: None,
        };
        assert!(surface.pixel_len().is_err());
    }

    #[test]
    fn surface_dirty_rects_union_and_memory_writes_resolve_to_pixels() {
        let mut surface = VirtualSurface {
            width: 8,
            height: 4,
            bpp: 16,
            pitch: 16,
            caps: 0x200,
            memory_va: 0x1000,
            desc_flags: 0,
            palette: None,
            dirty: None,
            attached_surface: None,
            source_color_key: None,
        };
        surface.mark_dirty(SurfaceRect {
            left: 1,
            top: 1,
            right: 2,
            bottom: 2,
        });
        surface.mark_dirty(SurfaceRect {
            left: 4,
            top: 0,
            right: 6,
            bottom: 3,
        });
        assert_eq!(
            surface.dirty,
            Some(SurfaceRect {
                left: 1,
                top: 0,
                right: 6,
                bottom: 3,
            })
        );
        assert!(surface.contains_memory_va(0x1000 + 16 + 6));
        assert_eq!(
            surface.memory_write_rect(0x1000 + 16 + 6),
            Some(SurfaceRect {
                left: 3,
                top: 1,
                right: 4,
                bottom: 2,
            })
        );
        assert!(surface.dirty_advances_frame(0x200));
        surface.attached_surface = Some(1);
        assert!(!surface.dirty_advances_frame(0x200));
    }

    #[test]
    fn bytes_per_pixel_for_bpp_has_legacy_floor() {
        assert_eq!(bytes_per_pixel_for_bpp(1), 1);
        assert_eq!(bytes_per_pixel_for_bpp(8), 1);
        assert_eq!(bytes_per_pixel_for_bpp(15), 2);
        assert_eq!(bytes_per_pixel_for_bpp(24), 3);
        assert_eq!(bytes_per_pixel_for_bpp(32), 4);
    }

    #[test]
    fn font_width_falls_back_to_half_height() {
        let font = VirtualFont {
            height: 18,
            width: 0,
            weight: 400,
        };
        assert_eq!(font.pixel_height(), 18);
        assert_eq!(font.pixel_width(), 9);
    }

    #[test]
    fn zero_logfont_height_uses_default_height() {
        let font = VirtualFont {
            height: 0,
            width: 9,
            weight: 700,
        };
        assert_eq!(font.pixel_height(), 16);
        assert_eq!(font.pixel_width(), 9);
        let font = VirtualFont {
            height: 0,
            width: 0,
            weight: 400,
        };
        assert_eq!(font.pixel_height(), 16);
        assert_eq!(font.pixel_width(), 8);
    }

    #[test]
    fn text_draw_bounds_trim_blank_leading_and_trailing_bytes() {
        let draw = VirtualTextDraw {
            frame_counter: 0,
            surface: 0x1000,
            x: 16,
            y: 16,
            colorref: 0x00ff_ffff,
            font_height: 16,
            font_width: 8,
            font_weight: 400,
            bytes: vec![0xA1, 0xA1, 0xA1, 0xA1, 0xC3, 0xB3, 0xC0, 0xBD],
        };
        let bounds = draw.bounds();
        assert_eq!(bounds.left, 48);
        assert_eq!(bounds.right, 80);
        assert!(!draw.covered_by_rect(SurfaceRect {
            left: 16,
            top: 16,
            right: 32,
            bottom: 32,
        }));
        assert!(!draw.intersects_rect(SurfaceRect {
            left: 16,
            top: 16,
            right: 32,
            bottom: 32,
        }));
        assert!(draw.covered_by_rect(SurfaceRect {
            left: 0,
            top: 0,
            right: 128,
            bottom: 64,
        }));
    }

    #[test]
    fn system_palette_overrides_legacy_visible_indices() {
        let palette = system_palette_entries();
        assert_eq!(
            (palette[15].red, palette[15].green, palette[15].blue),
            (255, 255, 255)
        );
        assert_eq!(
            (palette[63].red, palette[63].green, palette[63].blue),
            (255, 255, 255)
        );
        assert_eq!(
            (palette[50].red, palette[50].green, palette[50].blue),
            (255, 140, 239)
        );
        assert_eq!(
            (palette[52].red, palette[52].green, palette[52].blue),
            (255, 140, 239)
        );
    }

    #[test]
    fn effective_palette_falls_back_to_default_entry() {
        let palette = vec![PaletteEntry {
            red: 12,
            green: 34,
            blue: 56,
        }];
        assert_eq!(
            (
                effective_palette_entry(&palette, 0).red,
                effective_palette_entry(&palette, 0).green,
                effective_palette_entry(&palette, 0).blue,
            ),
            (12, 34, 56)
        );
        let fallback = effective_palette_entry(&palette, 1);
        assert_eq!(
            (fallback.red, fallback.green, fallback.blue),
            (
                default_palette_entry(1).red,
                default_palette_entry(1).green,
                default_palette_entry(1).blue,
            )
        );
    }

    #[test]
    fn palette_hash_uses_rgb_bytes_only() {
        let hash = hash_palette_entries(&[
            PaletteEntry {
                red: 1,
                green: 2,
                blue: 3,
            },
            PaletteEntry {
                red: 4,
                green: 5,
                blue: 6,
            },
        ]);
        assert_eq!(hash, hash_bytes_hex(&[1, 2, 3, 4, 5, 6]));
    }
}
