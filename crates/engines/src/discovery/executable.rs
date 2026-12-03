//! Identify native game programs and executable patch outputs on Unix.
use std::{
    fs::File,
    os::unix::fs::{FileExt, PermissionsExt},
    path::Path,
};

pub fn is_host_program(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return false;
    }
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut header = [0; 32];
    let Ok(length) = file.read_at(&mut header, 0) else {
        return false;
    };
    if header.starts_with(b"#!") {
        return true;
    }
    if length < header.len() {
        return false;
    }
    #[cfg(target_os = "macos")]
    return macho_program(&file, &header);
    #[cfg(not(target_os = "macos"))]
    {
        // Both ELF executables and position-independent executables have an entry address.
        let entry = match header[4] {
            1 => &header[24..28],
            2 => &header[24..32],
            _ => return false,
        };
        let kind = match header[5] {
            1 => u16::from_le_bytes([header[16], header[17]]),
            2 => u16::from_be_bytes([header[16], header[17]]),
            _ => return false,
        };
        header.starts_with(b"\x7fELF") && matches!(kind, 2 | 3) && entry.iter().any(|&b| b != 0)
    }
}

#[cfg(target_os = "macos")]
fn macho_program(file: &File, header: &[u8; 32]) -> bool {
    let mut slice = *header;
    let magic = u32::from_be_bytes(header[..4].try_into().unwrap());
    // The slices of a universal binary all have the same Mach-O file type.
    let first_slice = match magic {
        0xcafebabe => Some(u32::from_be_bytes(header[16..20].try_into().unwrap()) as u64),
        0xcafebabf => Some(u64::from_be_bytes(header[16..24].try_into().unwrap())),
        0xbebafeca => Some(u32::from_le_bytes(header[16..20].try_into().unwrap()) as u64),
        0xbfbafeca => Some(u64::from_le_bytes(header[16..24].try_into().unwrap())),
        _ => None,
    };
    if let Some(offset) = first_slice
        && file.read_exact_at(&mut slice, offset).is_err()
    {
        return false;
    }
    let kind = slice[12..16].try_into().unwrap();
    match u32::from_be_bytes(slice[..4].try_into().unwrap()) {
        0xfeedface | 0xfeedfacf => u32::from_be_bytes(kind) == 2,
        0xcefaedfe | 0xcffaedfe => u32::from_le_bytes(kind) == 2,
        _ => false,
    }
}
