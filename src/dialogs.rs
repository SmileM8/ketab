//! Small native Windows/Linux file dialogs used for fonts and library import/export.
//!
//! The reader's own "Open" browser stays dependency-free and cross-platform;
//! these helpers add the standard Windows pickers where a multi-select or a
//! save location is needed. They link only to the OS (`comdlg32.dll`), adding
//! no runtime libraries or installers.

use std::path::PathBuf;

/// Native open dialog. `filters` is a slice of `(label, "*.ext;*.ext")`.
/// Returns an empty list when the user cancels.
pub fn open_files(
    title: &str,
    filters: &[(&str, &str)],
    multiple: bool,
) -> Result<Vec<PathBuf>, String> {
    #[cfg(windows)]
    {
        win::open(title, filters, multiple)
    }
    #[cfg(not(windows))]
    {
        let dialog = rfd_dialog(title, filters);
        Ok(if multiple {
            dialog.pick_files().unwrap_or_default()
        } else {
            dialog.pick_file().into_iter().collect()
        })
    }
}

/// Native save dialog. Returns `None` when the user cancels.
pub fn save_file(
    title: &str,
    default_name: &str,
    filters: &[(&str, &str)],
    default_ext: &str,
) -> Result<Option<PathBuf>, String> {
    #[cfg(windows)]
    {
        win::save(title, default_name, filters, default_ext)
    }
    #[cfg(not(windows))]
    {
        let mut file_name = default_name.to_owned();
        if std::path::Path::new(&file_name).extension().is_none() && !default_ext.is_empty() {
            file_name.push('.');
            file_name.push_str(default_ext.trim_start_matches('.'));
        }

        Ok(rfd_dialog(title, filters)
            .set_file_name(file_name)
            .save_file())
    }
}

/// Build the double-NUL-terminated `lpstrFilter` UTF-16 list the Win32 dialog
/// expects. Pure function so the encoding is covered by tests on every OS.
pub fn encode_filter(filters: &[(&str, &str)]) -> Vec<u16> {
    let mut out = Vec::new();
    for (label, patterns) in filters {
        out.extend(label.encode_utf16());
        out.push(0);
        out.extend(patterns.encode_utf16());
        out.push(0);
    }
    if out.is_empty() {
        out.extend("All files".encode_utf16());
        out.push(0);
        out.extend("*.*".encode_utf16());
        out.push(0);
    }
    out.push(0);
    out
}

/// Parse the buffer filled by `GetOpenFileNameW` with `OFN_ALLOWMULTISELECT`.
/// A single selection is one NUL-terminated path. A multi-selection is the
/// directory, NUL, then each file name, then an empty string.
pub fn parse_selection_buffer(buf: &[u16]) -> Vec<PathBuf> {
    let mut parts: Vec<String> = Vec::new();
    for piece in buf.split(|&c| c == 0) {
        if piece.is_empty() {
            break;
        }
        parts.push(String::from_utf16_lossy(piece));
    }
    match parts.as_slice() {
        [] => Vec::new(),
        [single] => vec![PathBuf::from(single)],
        [dir, names @ ..] => {
            let base = PathBuf::from(dir);
            names.iter().map(|name| base.join(name)).collect()
        }
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, GetSaveFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
        OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn open(
        title: &str,
        filters: &[(&str, &str)],
        multiple: bool,
    ) -> Result<Vec<PathBuf>, String> {
        let filter = encode_filter(filters);
        let title = wide(title);
        // 64K UTF-16 units is the traditional large multi-select buffer and
        // comfortably holds thousands of names.
        let mut buf = vec![0u16; 65536];
        let mut flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        if multiple {
            flags |= OFN_ALLOWMULTISELECT;
        }
        let mut ofn = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            lpstrFilter: PCWSTR(filter.as_ptr()),
            nFilterIndex: 1,
            lpstrFile: PWSTR(buf.as_mut_ptr()),
            nMaxFile: buf.len() as u32,
            lpstrTitle: PCWSTR(title.as_ptr()),
            Flags: flags,
            ..Default::default()
        };
        let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
        if !ok {
            return Ok(Vec::new());
        }
        // The API writes NUL-separated strings; the whole buffer is NUL
        // terminated, so parsing stops at the first empty entry.
        Ok(parse_selection_buffer(&buf))
    }

    pub fn save(
        title: &str,
        default_name: &str,
        filters: &[(&str, &str)],
        default_ext: &str,
    ) -> Result<Option<PathBuf>, String> {
        let filter = encode_filter(filters);
        let title = wide(title);
        let ext = wide(default_ext.trim_start_matches('.'));
        let mut buf = vec![0u16; 4096];
        let name: Vec<u16> = default_name
            .encode_utf16()
            .take(buf.len().saturating_sub(1))
            .collect();
        buf[..name.len()].copy_from_slice(&name);
        let mut ofn = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            lpstrFilter: PCWSTR(filter.as_ptr()),
            nFilterIndex: 1,
            lpstrFile: PWSTR(buf.as_mut_ptr()),
            nMaxFile: buf.len() as u32,
            lpstrTitle: PCWSTR(title.as_ptr()),
            lpstrDefExt: if default_ext.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(ext.as_ptr())
            },
            Flags: OFN_EXPLORER
                | OFN_OVERWRITEPROMPT
                | OFN_PATHMUSTEXIST
                | OFN_HIDEREADONLY
                | OFN_NOCHANGEDIR,
            ..Default::default()
        };
        let ok = unsafe { GetSaveFileNameW(&mut ofn).as_bool() };
        if !ok {
            return Ok(None);
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let path = String::from_utf16_lossy(&buf[..end]);
        if path.is_empty() {
            Ok(None)
        } else {
            Ok(Some(PathBuf::from(path)))
        }
    }
}

#[cfg(not(windows))]
fn rfd_dialog(title: &str, filters: &[(&str, &str)]) -> rfd::FileDialog {
    let mut dialog = rfd::FileDialog::new().set_title(title);

    for &(label, patterns) in filters {
        let extensions: Vec<_> = patterns
            .split(';')
            .filter_map(|pattern| pattern.trim().strip_prefix("*."))
            .filter(|extension| *extension != "*")
            .collect();

        if !extensions.is_empty() {
            dialog = dialog.add_filter(label, &extensions);
        }
    }

    dialog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_has_double_nul_terminators() {
        let f = encode_filter(&[("Fonts", "*.ttf;*.otf"), ("All files", "*.*")]);
        let expected: Vec<u16> = "Fonts\0*.ttf;*.otf\0All files\0*.*\0\0"
            .encode_utf16()
            .collect();
        assert_eq!(f, expected);
        assert_eq!(
            &encode_filter(&[])[..],
            &"All files\0*.*\0\0".encode_utf16().collect::<Vec<_>>()[..]
        );
    }

    #[test]
    fn single_and_multi_selection_parse() {
        let one: Vec<u16> = "C:\\Books\\a.epub\0".encode_utf16().collect();
        assert_eq!(
            parse_selection_buffer(&one),
            vec![PathBuf::from("C:\\Books\\a.epub")]
        );
        let many: Vec<u16> = "C:\\Books\0a.epub\0b.pdf\0\0".encode_utf16().collect();
        assert_eq!(
            parse_selection_buffer(&many),
            vec![
                PathBuf::from("C:\\Books\\a.epub"),
                PathBuf::from("C:\\Books\\b.pdf")
            ]
        );
        assert!(parse_selection_buffer(&[0, 0]).is_empty());
    }
}
