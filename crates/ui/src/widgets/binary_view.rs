//! Viewer helpers for non-text HTTP responses (images and other binary payloads).

use apitester_core::models::ResponseData;
use egui::{ColorImage, Context, TextureHandle, TextureOptions};

/// Number of leading bytes shown in the hex preview of a binary response.
pub const HEX_PREVIEW_BYTES: usize = 512;

/// Lower-cased `Content-Type` of the response without parameters (e.g. `image/png`).
pub fn content_type(resp: &ResponseData) -> String {
    resp.headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .map(|h| {
            h.value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default()
}

/// True for raster image types the viewer can decode.
pub fn is_raster_image(content_type: &str) -> bool {
    matches!(
        content_type,
        "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp"
    )
}

/// True when the body must not be rendered as text.
pub fn is_binary(content_type: &str, body: &[u8]) -> bool {
    if is_raster_image(content_type) {
        return true;
    }
    let textual = content_type.starts_with("text/")
        || content_type.contains("json")
        || content_type.contains("xml")
        || content_type.contains("javascript")
        || content_type.contains("graphql")
        || content_type == "application/x-www-form-urlencoded";
    if textual {
        return false;
    }
    let sample = &body[..body.len().min(4096)];
    sample.contains(&0) || std::str::from_utf8(body).is_err()
}

/// Decodes an image body into a texture for display.
pub fn decode_image_texture(
    ctx: &Context,
    name: &str,
    body: &[u8],
) -> Result<TextureHandle, String> {
    let img = image::load_from_memory(body).map_err(|e| e.to_string())?;
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    Ok(ctx.load_texture(name, color, TextureOptions::LINEAR))
}

/// Classic `offset  hex  |ascii|` dump of the first [`HEX_PREVIEW_BYTES`] bytes.
pub fn hex_preview(body: &[u8]) -> String {
    let mut out = String::new();
    for (row, chunk) in body[..body.len().min(HEX_PREVIEW_BYTES)]
        .chunks(16)
        .enumerate()
    {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let ascii: String = chunk
            .iter()
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        out.push_str(&format!(
            "{:08x}  {:<47}  |{ascii}|\n",
            row * 16,
            hex.join(" ")
        ));
    }
    out
}

/// Suggested file name for "Save Response": `Content-Disposition` filename, else the last URL
/// path segment, else `response` with an extension that matches the content type.
pub fn suggested_file_name(resp: &ResponseData, url: &str) -> String {
    let from_disposition = resp
        .headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-disposition"))
        .and_then(|h| {
            h.value.split(';').find_map(|part| {
                let (k, v) = part.trim().split_once('=')?;
                k.trim()
                    .eq_ignore_ascii_case("filename")
                    .then(|| v.trim().trim_matches('"').to_string())
            })
        });
    let from_url = url
        .split(['?', '#'])
        .next()
        .and_then(|u| u.rsplit('/').next())
        .filter(|seg| seg.contains('.') && !seg.contains("{{"))
        .map(str::to_string);
    let candidate = from_disposition.or(from_url).unwrap_or_else(|| {
        let ct = content_type(resp);
        let ext = mime_extension(&ct);
        format!("response.{ext}")
    });
    sanitize_file_name(&candidate)
}

fn mime_extension(content_type: &str) -> &'static str {
    match content_type {
        "application/json" => "json",
        "application/xml" | "text/xml" => "xml",
        "text/html" => "html",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        _ => "bin",
    }
}

/// Keeps only the final path component so a server cannot suggest `../` paths.
fn sanitize_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if base.is_empty() || base == "." || base == ".." {
        "response.bin".into()
    } else {
        base.to_string()
    }
}

#[cfg(test)]
mod tests {
    use apitester_core::models::KeyValue;

    use super::*;

    fn resp(headers: &[(&str, &str)], body: &[u8]) -> ResponseData {
        ResponseData {
            headers: headers.iter().map(|(k, v)| KeyValue::new(*k, *v)).collect(),
            body: body.to_vec(),
            ..Default::default()
        }
    }

    #[test]
    fn detects_binary_and_text_bodies() {
        assert!(is_binary("image/png", b"anything"));
        assert!(is_binary("application/octet-stream", &[0, 159, 146, 150]));
        assert!(!is_binary("application/json", b"{\"a\":1}"));
        assert!(!is_binary("", b"plain text"));
        assert!(is_binary("", &[0xff, 0xfe, 0x00]));
    }

    #[test]
    fn suggests_safe_file_names() {
        let r = resp(
            &[(
                "Content-Disposition",
                "attachment; filename=\"../blob.bin\"",
            )],
            b"",
        );
        assert_eq!(suggested_file_name(&r, "http://h/download"), "blob.bin");
        let r = resp(&[("Content-Type", "image/png")], b"");
        assert_eq!(
            suggested_file_name(&r, "http://h/image.png?x=1"),
            "image.png"
        );
        assert_eq!(suggested_file_name(&r, "http://h/avatar"), "response.png");
    }

    #[test]
    fn hex_preview_formats_rows() {
        let dump = hex_preview(b"AB\x00");
        assert_eq!(dump, format!("00000000  {:<47}  |AB.|\n", "41 42 00"));
    }
}
