//! PNG output for rendered frames.

use std::io::{self, Write};
use std::path::Path;

use crate::render::Canvas;
use crate::util::ensure_parent;

fn encode<W: Write>(w: W, canvas: &Canvas) -> io::Result<()> {
    let mut encoder = png::Encoder::new(w, canvas.w as u32, canvas.h as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&canvas.buf)?;
    Ok(writer.finish()?)
}

/// Writes the canvas to `path` as a non-interlaced RGBA8 PNG, creating
/// parent directories as needed.
///
/// # Errors
/// Returns any I/O error from creating parent directories, the file, or
/// PNG encoding.
pub fn write_png(path: &Path, canvas: &Canvas) -> io::Result<()> {
    ensure_parent(path)?;
    let file = std::fs::File::create(path)?;
    encode(io::BufWriter::new(file), canvas)
}

/// Encodes the canvas to PNG bytes in memory.
pub fn png_bytes(canvas: &Canvas) -> Vec<u8> {
    let mut out = Vec::new();
    encode(&mut out, canvas).expect("in-memory PNG encoding cannot fail");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Rgb;

    #[test]
    fn png_roundtrip_preserves_dims_and_pixels() {
        let mut canvas = Canvas::new(37, 21);
        canvas.fill(Rgb(1, 2, 3));
        canvas.set_px(5, 7, Rgb(200, 100, 50));

        let bytes = png_bytes(&canvas);
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();

        assert_eq!((info.width, info.height), (37, 21));
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(&buf[..info.buffer_size()], canvas.buf.as_slice());
    }
}
