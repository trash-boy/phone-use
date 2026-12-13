//! Build-time only. Fetch the exact PP-OCRv5 mobile assets and their license.
//! The deployed worker does not download models, even if a file is missing.
use sha2::{Digest, Sha256};
use std::{env, fs, io, path::Path, process::Command};

#[path = "../src/assets.rs"]
mod assets;

const ASSETS: &[((&str, &str), &str)] = &[
    (
        assets::DETECTOR,
        "https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det_onnx/resolve/e6f4fa85f00e168c862bc462aebca69eef9b3d3d/inference.onnx",
    ),
    (
        assets::RECOGNIZER,
        "https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_rec_onnx/resolve/ed152b8b495f84de93cda5709d768548a9127622/inference.onnx",
    ),
    (
        assets::DICTIONARY,
        "https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/5cf92330404ea5860077b488557bdce2268e980e/ppocr/utils/dict/ppocrv5_dict.txt",
    ),
    (
        ("LICENSE", "3840c5c0c61c294264d2dd77b8777be6ddd90121ef4e0e64abcd22edea581d6e"),
        "https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/5cf92330404ea5860077b488557bdce2268e980e/LICENSE",
    ),
];

fn verify(path: &Path, expected: &str) -> io::Result<()> {
    if !path.symlink_metadata()?.is_file() || hex::encode(Sha256::digest(fs::read(path)?)) != expected {
        return Err(io::Error::other(format!("Invalid OCR asset {}", path.display())));
    }
    Ok(())
}

fn fetch(dir: &Path, name: &str, expected: &str, url: &str) -> io::Result<()> {
    let path = dir.join(name);
    if path.try_exists()? {
        return verify(&path, expected);
    }
    let staging = dir.join(format!(".{name}-{}", std::process::id()));
    fs::create_dir(&staging)?;
    let download = staging.join(name);
    let result = (|| {
        let status = Command::new("curl")
            .args([
                "-q",
                "--proto",
                "=https",
                "-fsSL",
                "--retry",
                "3",
                "--max-time",
                "300",
                "--max-filesize",
                "67108864",
                "--output",
            ])
            .arg(&download)
            .arg(url)
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!("Download failed for {name}")));
        }
        verify(&download, expected)?;
        fs::hard_link(&download, &path)
    })();
    let _ = fs::remove_file(download);
    fs::remove_dir(staging)?;
    result
}

fn main() -> io::Result<()> {
    let output = env::args_os().nth(1).ok_or_else(|| io::Error::other("Usage: fetch_models MODEL_DIR"))?;
    let dir = Path::new(&output);
    fs::create_dir_all(dir)?;
    for &((name, hash), url) in ASSETS {
        fetch(dir, name, hash, url)?;
        println!("Verified {name}");
    }
    Ok(())
}
