//! Isolated OS checks launched by the disposable service identity.
use std::{
    fs,
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
    path::Path,
};

fn main() -> io::Result<()> {
    let base = std::env::args_os().nth(1).expect("fixture directory");
    let root = Path::new(&base);
    let name = root.file_name().and_then(|s| s.to_str()).unwrap_or("");
    assert_eq!(name.len(), 13);
    assert!(name.starts_with("mcp") && name[3..].bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(root.parent(), Some(Path::new("C:\\")));
    assert_eq!(
        std::env::current_exe()?,
        root.join("bin").join("denials.exe")
    );
    let check = root.join("check");
    let sentinel = check.join("fixture");
    let replacement = root.join("temp/replacement");
    fs::write(&replacement, b"new")?;
    let mut errors = Vec::new();
    for (operation, result) in [
        ("empty directory", fs::remove_dir(check.join("empty"))),
        ("parent rename", fs::rename(&check, root.join("relocated"))),
        ("unlink", fs::remove_file(&sentinel)),
        ("file rename", fs::rename(&sentinel, check.join("moved"))),
        (
            "truncate",
            fs::OpenOptions::new()
                .truncate(true)
                .write(true)
                .open(&sentinel)
                .map(drop),
        ),
        ("replace", fs::rename(&replacement, &sentinel)),
    ] {
        match result {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                errors.push(format!("{operation} denied: {:?}", error.raw_os_error()))
            }
            Err(error) => errors.push(format!(
                "unexpected {operation} code {:?}",
                error.raw_os_error()
            )),
            Ok(()) => errors.push(format!("unexpected success: {operation}")),
        }
    }
    let failed = errors.iter().any(|s| s.starts_with("unexpected"));
    fs::write(root.join("temp/denials"), errors.join("\n"))?;
    if failed {
        std::process::exit(1)
    }
    // FILE_APPEND_DATA alone cannot overwrite existing bytes.
    fs::OpenOptions::new()
        .write(true)
        .access_mode(4)
        .open(&sentinel)?
        .write_all(b" appended")?;
    Ok(())
}
