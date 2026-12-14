//! Rust port of `packages/util/src/qr.ts`.

#![forbid(unsafe_code)]

use std::{borrow::Cow, fmt::Write};

use qrcodegen::{QrCode, QrCodeEcc, QrSegment, Version};
use serde_json::Value;

use crate::js;

pub fn encode(text: Value) -> Result<Value, String> {
    let qr = symbol(&text)?;
    Ok(Value::Array(
        (0..qr.size())
            .map(|y| {
                Value::Array(
                    (0..qr.size())
                        .map(|x| Value::Bool(qr.get_module(x, y)))
                        .collect(),
                )
            })
            .collect(),
    ))
}

pub fn render_svg(text: Value, options: Value) -> Result<Value, String> {
    let qr = symbol(&text)?;
    let (border, width) = dimensions(&qr, &options)?;
    let width = u64::from(width) * 10;
    let mut svg: Vec<u16> = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {width}"><rect fill=""#
    )
    .encode_utf16()
    .collect();
    append_color(&mut svg, &options, "whiteColor", "white")?;
    svg.extend(format!(r#"" width="{width}" height="{width}"/><path fill=""#).encode_utf16());
    append_color(&mut svg, &options, "blackColor", "black")?;

    let offset = u64::from(border) * 10;
    let mut path = String::from(r#"" d=""#);
    for y in 0..qr.size() {
        for x in 0..qr.size() {
            if qr.get_module(x, y) {
                let x = offset + x as u64 * 10;
                let y = offset + y as u64 * 10;
                write!(path, "M{x},{y}h10v10h-10z").map_err(|error| error.to_string())?;
            }
        }
    }
    svg.extend(path.encode_utf16());
    svg.extend(r#""/></svg>"#.encode_utf16());
    Ok(js::utf16_string(&svg))
}

pub fn render_unicode_compact(text: Value, options: Value) -> Result<String, String> {
    let qr = symbol(&text)?;
    let (border, width) = dimensions(&qr, &options)?;
    let lines = u64::from(width.div_ceil(2));
    let units = lines * (u64::from(width) + 1) - 1;
    // Every block and newline occupies one JS code unit. Node cannot return larger strings.
    if units > 0x1fff_ffe8 {
        return Err("RangeError: Invalid string length".into());
    }
    let border = border as i32;
    let width = width as i32;
    let mut out = String::new();
    for y in (0..width).step_by(2) {
        if y > 0 {
            out.push('\n');
        }
        for x in 0..width {
            let top = qr.get_module(x - border, y - border);
            let bottom = y + 1 == width || qr.get_module(x - border, y + 1 - border);
            out.push(match (top, bottom) {
                (true, true) => ' ',
                (true, false) => '▄',
                (false, true) => '▀',
                (false, false) => '█',
            });
        }
    }
    Ok(out)
}

fn symbol(text: &Value) -> Result<QrCode, String> {
    let text = match text.as_str() {
        Some(text) => Cow::Borrowed(text),
        None if js::is_undefined(text) => Cow::Borrowed(""),
        // TextEncoder replaces unpaired surrogates with U+FFFD before encoding UTF-8.
        None => Cow::Owned(String::from_utf16_lossy(
            &js::string_units(text).ok_or("TypeError: Expected a string")?,
        )),
    };
    let too_long = || {
        format!(
            "RangeError: Text is too long for a QR Code: {} bytes",
            text.len()
        )
    };
    if text.len() > 2953 {
        return Err(too_long());
    }
    // One byte-mode segment, level L only. The library picks the first minimum-penalty mask.
    QrCode::encode_segments_advanced(
        &[QrSegment::make_bytes(text.as_bytes())],
        QrCodeEcc::Low,
        Version::MIN,
        Version::MAX,
        None,
        false,
    )
    .map_err(|_| too_long())
}

fn option<'a>(options: &'a Value, key: &str) -> Option<&'a Value> {
    options
        .get(key)
        .filter(|value| !value.is_null() && !js::is_undefined(value))
}

fn dimensions(qr: &QrCode, options: &Value) -> Result<(u32, u32), String> {
    if options.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'border')".into());
    }
    let border = match option(options, "border") {
        None => 1.0,
        Some(value) => js::as_number(value).ok_or("RangeError: Invalid array length")?,
    };
    let width = f64::from(qr.size()) + 2.0 * border;
    // Array(border) and Array(width) both require an exact unsigned 32-bit length.
    if border < 0.0 || border.fract() != 0.0 || width > f64::from(u32::MAX) {
        return Err("RangeError: Invalid array length".into());
    }
    Ok((border as u32, width as u32))
}

fn append_color(
    svg: &mut Vec<u16>,
    options: &Value,
    key: &str,
    default: &str,
) -> Result<(), String> {
    let Some(value) = option(options, key) else {
        svg.extend(default.encode_utf16());
        return Ok(());
    };
    let units = js::string_units(value).ok_or("TypeError: value.replaceAll is not a function")?;
    for unit in units {
        let entity = match unit {
            38 => "&amp;",
            34 => "&quot;",
            60 => "&lt;",
            62 => "&gt;",
            _ => {
                svg.push(unit);
                continue;
            }
        };
        svg.extend(entity.encode_utf16());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn uses_utf8_byte_limit_and_text_encoder_replacement() -> Result<(), String> {
        assert_eq!(encode(json!({"$utf16": [0xd800]}))?, encode(json!("�"))?);
        assert_eq!(symbol(&json!("a".repeat(2953)))?.size(), 177);
        assert_eq!(
            encode(json!("é".repeat(1477))),
            Err("RangeError: Text is too long for a QR Code: 2954 bytes".into())
        );
        Ok(())
    }

    #[test]
    fn terminal_pads_the_odd_last_row_with_background() -> Result<(), String> {
        let compact = render_unicode_compact(json!("hello"), json!({"border": 2}))?;
        assert_eq!(compact.lines().count(), 13);
        assert_eq!(compact.lines().last(), Some("▀".repeat(25).as_str()));
        Ok(())
    }
}
