use std::path::Path;

/// Six-bucket kind table; an unknown extension is `other`, never an error.
pub(crate) fn kind_for_extension(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "pdf" | "txt" | "text" | "md" | "markdown" | "doc" | "docx" | "rtf" | "odt" => {
            "document"
        }
        "rs" | "py" | "js" | "jsx" | "ts" | "tsx" | "go" | "c" | "h" | "cc" | "cpp"
        | "hpp" | "java" | "rb" | "sh" | "toml" | "yaml" | "yml" | "sql" => "code",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "tiff" => "image",
        "csv" | "tsv" | "jsonl" | "parquet" | "xls" | "xlsx" => "data",
        "zip" | "tar" | "gz" | "bz2" | "xz" | "7z" | "rar" => "archive",
        _ => "other",
    }
}

/// Coarse MIME table for metadata only; no parsing of file contents.
pub(crate) fn mime_for_extension(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "pdf" => "application/pdf",
        "txt" | "text" | "md" | "markdown" => "text/plain",
        "rs" => "text/x-rust",
        "json" | "jsonl" => "application/json",
        "csv" => "text/csv",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

pub(crate) fn extension_of_path(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Extension from a URL path, ignoring query string and fragment.
pub(crate) fn extension_of(text: &str) -> String {
    let path = text.split(|c| c == '?' || c == '#').next().unwrap_or(text);
    extension_of_path(Path::new(path))
}

/// Safe origin hint for the `source_uri` property: strips quotes and line
/// breaks (which would corrupt a response or log line) and percent-encodes
/// non-ASCII bytes.
pub(crate) fn sanitize_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '"' | '\r' | '\n' => {}
            c if c.is_ascii() => out.push(c),
            c => {
                let mut buf = [0_u8; 4];
                for &byte in c.encode_utf8(&mut buf).as_bytes() {
                    out.push('%');
                    out.push_str(&format!("{byte:02X}"));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_maps_to_expected_kind() {
        assert_eq!(kind_for_extension("pdf"), "document");
        assert_eq!(kind_for_extension("text"), "document");
        assert_eq!(kind_for_extension("rs"), "code");
        assert_eq!(kind_for_extension("png"), "image");
        assert_eq!(kind_for_extension("csv"), "data");
        assert_eq!(kind_for_extension("zip"), "archive");
        assert_eq!(kind_for_extension("definitely-unknown"), "other");
    }

    #[test]
    fn filename_sanitizer_strips_quotes_and_line_breaks() {
        assert_eq!(sanitize_filename("a\"b\r\nc.txt"), "abc.txt");
        assert_eq!(sanitize_filename("café.txt"), "caf%C3%A9.txt");
    }
}
