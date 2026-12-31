use core::fmt;

/// An opaque 8-bit sRGB color triplet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    /// Creates an sRGB color from 8-bit channels.
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Creates an sRGB color from a packed `0xRRGGBB` integer.
    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as u8,
            g: ((hex >> 8) & 0xff) as u8,
            b: (hex & 0xff) as u8,
        }
    }

    /// Packs the color into `0x00RRGGBB`.
    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }
}

/// An 8-bit sRGBA color with alpha channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    /// Creates an sRGBA color from 8-bit channels.
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Creates an sRGBA color from a packed `0xRRGGBBAA` integer.
    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 24) & 0xff) as u8,
            g: ((hex >> 16) & 0xff) as u8,
            b: ((hex >> 8) & 0xff) as u8,
            a: (hex & 0xff) as u8,
        }
    }

    /// Packs the color into `0xRRGGBBAA`.
    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 24) | ((self.g as u32) << 16) | ((self.b as u32) << 8) | (self.a as u32)
    }
}

/// Typed theme color value backed by sRGBA channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color(Rgba);

impl Color {
    /// Creates an opaque color from 8-bit RGB channels.
    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self(Rgba::new(r, g, b, 255))
    }

    /// Creates a color from 8-bit RGBA channels.
    pub const fn from_rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self(Rgba::new(r, g, b, a))
    }

    /// Creates an opaque color from a packed `0xRRGGBB` hex literal.
    pub const fn from_hex(hex: u32) -> Self {
        let rgb = Rgb::from_hex(hex);
        Self(Rgba::new(rgb.r, rgb.g, rgb.b, 255))
    }

    /// Creates a color from a packed `0xRRGGBBAA` hex literal.
    pub const fn from_hex_rgba(hex: u32) -> Self {
        Self(Rgba::from_hex(hex))
    }

    /// Returns a copy of this color with a new 8-bit alpha value.
    pub const fn with_alpha(self, a: u8) -> Self {
        Self(Rgba { a, ..self.0 })
    }

    /// Returns a copy of this color with a normalized alpha in `0.0..=1.0`.
    pub const fn with_alpha_f32(self, alpha: f32) -> Self {
        let a = if alpha >= 1.0 {
            255
        } else if alpha > 0.0 {
            (alpha * 255.0 + 0.5) as u8
        } else {
            0
        };
        Self(Rgba { a, ..self.0 })
    }

    /// Returns the RGB channels without alpha.
    pub const fn rgb(self) -> Rgb {
        Rgb::new(self.0.r, self.0.g, self.0.b)
    }

    /// Returns all four RGBA channels.
    pub const fn rgba(self) -> Rgba {
        self.0
    }

    /// Returns `true` when the alpha channel is fully opaque (`255`).
    pub const fn is_opaque(self) -> bool {
        self.0.a == 255
    }

    /// Packs the RGB channels into `0x00RRGGBB`.
    pub const fn to_u32_rgb(self) -> u32 {
        self.rgb().to_u32()
    }

    /// Packs the RGBA channels into `0xRRGGBBAA`.
    pub const fn to_u32_rgba(self) -> u32 {
        self.0.to_u32()
    }

    /// Converts RGBA channels into normalized `[r, g, b, a]` floats in `0.0..=1.0`.
    pub const fn to_f32_rgba(self) -> [f32; 4] {
        [
            self.0.r as f32 / 255.0,
            self.0.g as f32 / 255.0,
            self.0.b as f32 / 255.0,
            self.0.a as f32 / 255.0,
        ]
    }
}

impl From<Rgb> for Color {
    fn from(value: Rgb) -> Self {
        Self::from_rgb(value.r, value.g, value.b)
    }
}

impl From<Rgba> for Color {
    fn from(value: Rgba) -> Self {
        Self(value)
    }
}

impl From<Color> for Rgb {
    fn from(value: Color) -> Self {
        value.rgb()
    }
}

impl From<Color> for Rgba {
    fn from(value: Color) -> Self {
        value.rgba()
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.a == 255 {
            write!(f, "#{:02x}{:02x}{:02x}", self.0.r, self.0.g, self.0.b)
        } else {
            write!(
                f,
                "#{:02x}{:02x}{:02x}{:02x}",
                self.0.r, self.0.g, self.0.b, self.0.a
            )
        }
    }
}
