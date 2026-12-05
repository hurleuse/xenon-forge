//! The exception directory: the function table that the kernel searches to
//! unwind a frame and to find its language handler (`RtlLookupFunctionEntry`).
//!
//! clang emits one 8-byte entry per function into `.pdata`, the function's
//! address and a packed word of its type and its function and prologue
//! lengths in instructions, big-endian. The linker script gathers them into
//! one section and the linker resolves the addresses. The kernel binary
//! searches the table by address, so the entries are sorted here.

use rootcause::IntoReport;

use crate::error::Result;
use crate::error::XexLinkError;
use crate::pe;

const ENTRY_LEN: usize = 8;

/// The RVA and size of the exception directory: the `.pdata` section of
/// `sections` with its entries sorted by address. `None` without one.
pub fn exception_directory(sections: &mut [pe::Section]) -> Result<Option<pe::DataDirectory>> {
    let mut tables = sections
        .iter_mut()
        .filter(|section| section.name.starts_with(b".pdata"));
    let Some(table) = tables.next() else {
        return Ok(None);
    };
    if tables.next().is_some() {
        return Err(XexLinkError::SplitFunctionTable.into_report());
    }

    let len = table.data.len();
    if len % ENTRY_LEN != 0 || len as u32 != table.virtual_size {
        return Err(XexLinkError::PartialRecord {
            name: ".pdata".to_string(),
            size: table.virtual_size as usize,
            record_size: ENTRY_LEN,
        }
        .into_report());
    }

    let mut entries = table.data.as_chunks::<ENTRY_LEN>().0.to_vec();
    entries.sort_unstable_by_key(begin);
    for pair in entries.windows(2) {
        if end(&pair[0]) > begin(&pair[1]) {
            return Err(XexLinkError::OverlappingFunctions {
                first: begin(&pair[0]),
                second: begin(&pair[1]),
            }
            .into_report());
        }
    }
    table.data = entries.concat();

    Ok(Some(pe::DataDirectory {
        rva: table.rva,
        size: len as u32,
    }))
}

fn begin(entry: &[u8; ENTRY_LEN]) -> u32 {
    u32::from_be_bytes(entry[..4].try_into().unwrap())
}

/// The address after the function: the function length is bits 8-29 of the
/// second word.
fn end(entry: &[u8; ENTRY_LEN]) -> u32 {
    let word = u32::from_be_bytes(entry[4..].try_into().unwrap());

    begin(entry) + ((word >> 8) & 0x3f_ffff) * 4
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(begin: u32, instructions: u32, prologue: u32) -> Vec<u8> {
        let word = (1 << 30) | (instructions << 8) | prologue;
        [begin.to_be_bytes(), word.to_be_bytes()].concat()
    }

    fn section(name: &[u8], data: Vec<u8>) -> pe::Section {
        let mut padded = [0; 8];
        padded[..name.len()].copy_from_slice(name);
        pe::Section {
            name: padded,
            rva: 0x2000,
            virtual_size: data.len() as u32,
            data,
            characteristics: pe::SCN_INITIALIZED_DATA | pe::SCN_MEM_READ,
        }
    }

    #[test]
    fn sorts_the_entries_by_address() {
        let mut sections = vec![
            section(b".text", vec![0; 0x40]),
            section(
                b".pdata",
                [entry(0x8201_0020, 4, 2), entry(0x8201_0000, 8, 3)].concat(),
            ),
        ];

        let directory = exception_directory(&mut sections).unwrap().unwrap();

        assert_eq!((directory.rva, directory.size), (0x2000, 16));
        assert_eq!(
            sections[1].data,
            [entry(0x8201_0000, 8, 3), entry(0x8201_0020, 4, 2)].concat()
        );
    }

    #[test]
    fn no_function_table_no_directory() {
        let mut sections = vec![section(b".text", vec![0; 0x40])];

        assert!(exception_directory(&mut sections).unwrap().is_none());
    }

    #[test]
    fn rejects_overlapping_functions() {
        let mut sections = vec![section(
            b".pdata",
            [entry(0x8201_0000, 9, 3), entry(0x8201_0020, 4, 2)].concat(),
        )];

        let error = exception_directory(&mut sections).unwrap_err();

        assert!(matches!(
            error.current_context(),
            XexLinkError::OverlappingFunctions {
                first: 0x8201_0000,
                second: 0x8201_0020
            }
        ));
    }

    #[test]
    fn rejects_a_split_table() {
        let mut sections = vec![
            section(b".pdata", entry(0x8201_0000, 8, 3)),
            section(b".pdata.f", entry(0x8201_0020, 4, 2)),
        ];

        let error = exception_directory(&mut sections).unwrap_err();

        assert!(matches!(
            error.current_context(),
            XexLinkError::SplitFunctionTable
        ));
    }

    #[test]
    fn rejects_a_partial_entry() {
        let mut sections = vec![section(b".pdata", vec![0; 12])];

        let error = exception_directory(&mut sections).unwrap_err();

        assert!(matches!(
            error.current_context(),
            XexLinkError::PartialRecord { size: 12, .. }
        ));
    }
}
