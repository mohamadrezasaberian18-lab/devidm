//! File-type categories used for organisation and filtering.

use crate::fsutil::split_ext;

pub const CATEGORIES: &[&str] = &["Video", "Music", "Archives", "Documents", "Programs", "Images", "Models", "Other"];

pub fn category_for(name: &str) -> &'static str {
    let ext = split_ext(name).1.unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "flv" | "m4v" | "ts" | "mpg" | "mpeg" | "3gp" => "Video",
        "mp3" | "flac" | "aac" | "m4a" | "ogg" | "opus" | "wav" | "wma" | "alac" => "Music",
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso" | "img" | "tgz" | "cab" => "Archives",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "rtf" | "odt" | "ods" | "csv" | "epub"
        | "md" => "Documents",
        "exe" | "msi" | "msix" | "appx" | "apk" | "dmg" | "pkg" | "deb" | "rpm" | "appimage" | "bat" | "cmd" | "ps1" => {
            "Programs"
        }
        "gguf" | "safetensors" | "onnx" | "ckpt" | "pt" | "pth" | "ggml" | "tflite" => "Models",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "tif" | "tiff" | "heic" | "avif" | "ico" => "Images",
        _ => "Other",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn categorises() {
        assert_eq!(super::category_for("movie.MKV"), "Video");
        assert_eq!(super::category_for("setup.exe"), "Programs");
        assert_eq!(super::category_for("noext"), "Other");
        assert_eq!(super::category_for("llama-Q4_K_M.gguf"), "Models");
        assert_eq!(super::category_for("model-00001-of-00002.safetensors"), "Models");
    }
}
