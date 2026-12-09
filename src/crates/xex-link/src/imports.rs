use std::collections::BTreeMap;

use byteorder::BigEndian;
use byteorder::ByteOrder;
use object::Object;
use object::ObjectSection;
use rootcause::IntoReport;
use xenon_types::Sha1Hash;
use xenon_types::Version;
use xex2::imports::ImportLibrary;

use crate::elf::is_allocated;
use crate::elf::is_record_section;
use crate::elf::record_section;
use crate::error::Result;
use crate::error::XexLinkError;
use crate::pe;

// Metadata sections for custom import libraries. Both are consumed here and
// omitted from the PE image.
pub const IMPORT_LIBRARY_SECTION: &str = ".ximportlibs";
pub const VARIABLE_LIBRARY_SECTION: &str = ".xvarlibs";

// Magic word ("XILB") at the start of every custom library descriptor.
const IMPORT_LIBRARY_MAGIC: u32 = 0x5849_4c42;
const IMPORT_LIBRARY_HEADER_SIZE: usize = 20;
const VARIABLE_LIBRARY_RECORD_SIZE: usize = 8;

// Each import thunk is a 16-byte loader record.
const THUNK_SIZE: usize = 16;
const RECORD_TYPE_THUNK: u32 = 1;
const RECORD_TYPE_CUSTOM_THUNK: u32 = 0x81;

// Each data import is a 4-byte slot holding `library << 16 | ordinal` that the
// loader replaces with the export address.
const VARIABLE_SIZE: usize = 4;
const RECORD_TYPE_CUSTOM_VARIABLE: u32 = 0x80;

// Import library index -> exporting module. The xbox360-sys thunks encode the index.
pub const LIBRARIES: &[ExportingModule] = &[
    ExportingModule {
        name: "xboxkrnl.exe",
        import_id: 0x45dc_17e0,
    },
    ExportingModule {
        name: "xam.xex",
        import_id: 0xfca1_5c76,
    },
    ExportingModule {
        name: "xbdm.xex",
        import_id: 0xeceb_8109,
    },
];

/// An importable system module. The loader rejects an import library whose
/// `import_id` differs from the module number in the exporter's export table.
#[derive(Debug, PartialEq)]
pub struct ExportingModule {
    pub name: &'static str,
    pub import_id: u32,
}

/// Metadata for a custom import library, read from `.ximportlibs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomImportLibrary {
    pub name: String,
    pub import_id: u32,
    pub version: Option<Version>,
    pub min_version: Option<Version>,
}

/// Target library of an import thunk or data import slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportLibraryRef {
    /// Built-in system module index into `LIBRARIES`.
    Builtin(u8),
    /// Self-describing module from `.ximportlibs`.
    Custom(CustomImportLibrary),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum LibraryKey {
    Builtin(u8),
    Custom(String),
}

struct LibraryEntry {
    spec: Option<CustomImportLibrary>,
    records: Vec<u32>,
}

/// One imported function thunk.
pub struct Thunk {
    va: u32,
    library: ImportLibraryRef,
    ordinal: u16,
}

/// One imported data export.
pub struct Variable {
    va: u32,
    library: ImportLibraryRef,
    ordinal: u16,
}

/// Import table and the IAT bytes the loader reads.
#[derive(Debug)]
pub struct DirectImports {
    pub libraries: Vec<ImportLibrary>,
    pub iat: Vec<u8>,
}

/// Scan `.ximportlibs` and `.ximportlibs.*` and return every custom import
/// library descriptor keyed by its virtual address.
pub fn collect_import_libraries(elf: &object::File) -> Result<BTreeMap<u32, CustomImportLibrary>> {
    let mut descriptors = BTreeMap::new();
    for sec in elf.sections() {
        let Ok(name) = sec.name() else {
            continue;
        };
        if !is_record_section(name, IMPORT_LIBRARY_SECTION) || !is_allocated(&sec) {
            continue;
        }

        let base = sec.address() as u32;
        if base % 4 != 0 {
            return Err(XexLinkError::BadImportLibraryDescriptor {
                va: base,
                reason: "section is not 4-byte aligned".to_string(),
            }
            .into_report());
        }
        let data = sec.data().map_err(|e| XexLinkError::Elf(e).into_report())?;
        let mut offset = 0usize;
        while offset < data.len() {
            if offset + 4 <= data.len() && BigEndian::read_u32(&data[offset..offset + 4]) == 0 {
                offset += 4;
                continue;
            }
            let va = base + offset as u32;
            let (library, size) = parse_import_library_descriptor(va, &data[offset..])?;
            descriptors.insert(va, library);
            offset += size;
        }
    }

    Ok(descriptors)
}

fn parse_import_library_descriptor(va: u32, bytes: &[u8]) -> Result<(CustomImportLibrary, usize)> {
    let fail = |reason: &str| {
        XexLinkError::BadImportLibraryDescriptor {
            va,
            reason: reason.to_string(),
        }
        .into_report()
    };

    if bytes.len() < IMPORT_LIBRARY_HEADER_SIZE {
        return Err(fail("truncated descriptor header"));
    }

    let magic = BigEndian::read_u32(&bytes[0..4]);
    if magic != IMPORT_LIBRARY_MAGIC {
        return Err(fail("unexpected descriptor magic"));
    }

    let import_id = BigEndian::read_u32(&bytes[4..8]);
    let version_raw = BigEndian::read_u32(&bytes[8..12]);
    let min_version_raw = BigEndian::read_u32(&bytes[12..16]);
    let name_len = BigEndian::read_u32(&bytes[16..20]) as usize;
    if name_len == 0 || name_len > 255 {
        return Err(fail("library name length must be 1..=255 bytes"));
    }

    let end = IMPORT_LIBRARY_HEADER_SIZE + name_len;
    let total = end.next_multiple_of(4);
    if bytes.len() < total {
        return Err(fail("truncated library name"));
    }

    let name_bytes = &bytes[IMPORT_LIBRARY_HEADER_SIZE..end];
    if !name_bytes.iter().all(|b| (0x20..=0x7e).contains(b)) {
        return Err(fail("library name must be printable ASCII"));
    }
    if bytes[end..total].iter().any(|&b| b != 0) {
        return Err(fail("non-zero alignment padding in descriptor"));
    }
    let name = std::str::from_utf8(name_bytes)
        .map_err(|_| fail("library name is not UTF-8"))?
        .to_string();

    Ok((
        CustomImportLibrary {
            name,
            import_id,
            version: (version_raw != 0).then(|| Version::from(version_raw)),
            min_version: (min_version_raw != 0).then(|| Version::from(min_version_raw)),
        },
        total,
    ))
}

/// Scan `.xvarlibs` and `.xvarlibs.*` and return the descriptor VA for each
/// custom data import slot VA.
pub fn collect_variable_libraries(elf: &object::File) -> Result<BTreeMap<u32, u32>> {
    let mut mapping = BTreeMap::new();
    for sec in elf.sections() {
        let Some((_, data)) =
            record_section(&sec, VARIABLE_LIBRARY_SECTION, VARIABLE_LIBRARY_RECORD_SIZE)?
        else {
            continue;
        };

        for slot in data.as_chunks::<VARIABLE_LIBRARY_RECORD_SIZE>().0 {
            let var_va = BigEndian::read_u32(&slot[0..4]);
            let descriptor_va = BigEndian::read_u32(&slot[4..8]);
            if var_va == 0 {
                continue;
            }
            if mapping.insert(var_va, descriptor_va).is_some() {
                return Err(XexLinkError::DuplicateVariableLibrary { va: var_va }.into_report());
            }
        }
    }

    Ok(mapping)
}

/// Scan `.xthunks` and every `.xthunks.*` section and return every import
/// thunk with its VA, library, and ordinal.
pub fn collect_thunks(
    elf: &object::File,
    custom_libraries: &BTreeMap<u32, CustomImportLibrary>,
) -> Result<Vec<Thunk>> {
    const THUNK_SECTION: &str = ".xthunks";

    let mut thunks = Vec::new();
    for sec in elf.sections() {
        let Some((base, data)) = record_section(&sec, THUNK_SECTION, THUNK_SIZE)? else {
            continue;
        };

        for (index, slot) in data.as_chunks::<THUNK_SIZE>().0.iter().enumerate() {
            let record = BigEndian::read_u32(&slot[0..4]);
            if record == 0 {
                continue;
            }

            let va = base + (index * THUNK_SIZE) as u32;
            let library = match (record >> 24) & 0xFF {
                RECORD_TYPE_THUNK => ImportLibraryRef::Builtin(((record >> 16) & 0xFF) as u8),
                RECORD_TYPE_CUSTOM_THUNK => {
                    if (record >> 16) & 0xFF != 0 {
                        return Err(XexLinkError::BadThunk { va, record }.into_report());
                    }
                    let descriptor_va = BigEndian::read_u32(&slot[4..8]);
                    let library = custom_libraries.get(&descriptor_va).ok_or_else(|| {
                        XexLinkError::MissingImportLibrary { va, descriptor_va }.into_report()
                    })?;
                    ImportLibraryRef::Custom(library.clone())
                }
                _ => return Err(XexLinkError::BadThunk { va, record }.into_report()),
            };

            thunks.push(Thunk {
                va,
                library,
                ordinal: (record & 0xFFFF) as u16,
            });
        }
    }

    thunks.sort_by_key(|thunk| thunk.va);

    Ok(thunks)
}

/// Scan `.xvars` and every `.xvars.*` section and return every data import
/// slot.
pub fn collect_variables(
    elf: &object::File,
    custom_libraries: &BTreeMap<u32, CustomImportLibrary>,
    variable_libraries: &BTreeMap<u32, u32>,
) -> Result<Vec<Variable>> {
    const VARIABLE_SECTION: &str = ".xvars";

    let mut variables = Vec::new();
    for sec in elf.sections() {
        let Some((base, data)) = record_section(&sec, VARIABLE_SECTION, VARIABLE_SIZE)? else {
            continue;
        };

        for (index, slot) in data.as_chunks::<VARIABLE_SIZE>().0.iter().enumerate() {
            let record = BigEndian::read_u32(slot);
            if record == 0 {
                continue;
            }

            let va = base + (index * VARIABLE_SIZE) as u32;
            let library = match record >> 24 {
                0 => ImportLibraryRef::Builtin(((record >> 16) & 0xFF) as u8),
                RECORD_TYPE_CUSTOM_VARIABLE => {
                    if (record >> 16) & 0xFF != 0 {
                        return Err(XexLinkError::BadVariable { va, record }.into_report());
                    }
                    let descriptor_va = *variable_libraries
                        .get(&va)
                        .ok_or_else(|| XexLinkError::MissingVariableLibrary { va }.into_report())?;
                    let library = custom_libraries.get(&descriptor_va).ok_or_else(|| {
                        XexLinkError::MissingImportLibrary { va, descriptor_va }.into_report()
                    })?;
                    ImportLibraryRef::Custom(library.clone())
                }
                _ => return Err(XexLinkError::BadVariable { va, record }.into_report()),
            };

            variables.push(Variable {
                va,
                library,
                ordinal: (record & 0xFFFF) as u16,
            });
        }
    }

    variables.sort_by_key(|variable| variable.va);

    Ok(variables)
}

fn register_library(
    by_library: &mut BTreeMap<LibraryKey, LibraryEntry>,
    library: &ImportLibraryRef,
) -> Result<LibraryKey> {
    match library {
        ImportLibraryRef::Builtin(index) => {
            if LIBRARIES.get(*index as usize).is_none() {
                return Err(XexLinkError::UnknownLibrary(*index).into_report());
            }
            let key = LibraryKey::Builtin(*index);
            by_library.entry(key.clone()).or_insert_with(|| LibraryEntry {
                spec: None,
                records: Vec::new(),
            });
            Ok(key)
        }
        ImportLibraryRef::Custom(spec) => {
            if LIBRARIES
                .iter()
                .any(|builtin| builtin.name.eq_ignore_ascii_case(&spec.name))
            {
                return Err(XexLinkError::ConflictingImportLibrary {
                    name: spec.name.clone(),
                }
                .into_report());
            }
            let key = LibraryKey::Custom(spec.name.to_ascii_lowercase());
            match by_library.get(&key) {
                Some(existing)
                    if existing.spec.as_ref().is_none_or(|prev| {
                        prev.import_id != spec.import_id
                            || prev.version != spec.version
                            || prev.min_version != spec.min_version
                            || !prev.name.eq_ignore_ascii_case(&spec.name)
                    }) =>
                {
                    return Err(XexLinkError::ConflictingImportLibrary {
                        name: spec.name.clone(),
                    }
                    .into_report());
                }
                Some(_) => {}
                None => {
                    by_library.insert(
                        key.clone(),
                        LibraryEntry {
                            spec: Some(spec.clone()),
                            records: Vec::new(),
                        },
                    );
                }
            }
            Ok(key)
        }
    }
}

/// Build the IAT required by the XEX loader (returned for placement at
/// `iat_va`), pair each slot with its function thunk, and list data import
/// slots in the import table.
pub fn prepare_direct_imports(
    thunks: &[Thunk],
    variables: &[Variable],
    sections: &mut [pe::Section],
    base: u32,
    iat_va: u32,
    version: Version,
    version_min: Version,
) -> Result<DirectImports> {
    const RECORD_TYPE_THUNK_TARGET: u32 = 2;

    if thunks.is_empty() && variables.is_empty() {
        return Ok(DirectImports {
            libraries: Vec::new(),
            iat: Vec::new(),
        });
    }

    let mut by_library: BTreeMap<LibraryKey, LibraryEntry> = BTreeMap::new();
    let mut thunk_keys = Vec::with_capacity(thunks.len());
    for thunk in thunks {
        thunk_keys.push(register_library(&mut by_library, &thunk.library)?);
    }
    let mut variable_keys = Vec::with_capacity(variables.len());
    for variable in variables {
        variable_keys.push(register_library(&mut by_library, &variable.library)?);
    }

    if by_library.len() > usize::from(u8::MAX) {
        return Err(XexLinkError::TooManyImportLibraries {
            count: by_library.len(),
        }
        .into_report());
    }

    let dense_library_indices: BTreeMap<LibraryKey, u8> = by_library
        .keys()
        .enumerate()
        .map(|(index, key)| (key.clone(), index as u8))
        .collect();

    let mut iat = Vec::with_capacity(thunks.len() * 4);
    for (index, (thunk, key)) in thunks.iter().zip(&thunk_keys).enumerate() {
        let library_index = dense_library_indices[key];
        let slot = record_slot(sections, base, thunk.va, THUNK_SIZE)
            .ok_or_else(|| XexLinkError::ImportSlotOutsideImage { va: thunk.va }.into_report())?;
        let thunk_record =
            (RECORD_TYPE_THUNK << 24) | (u32::from(library_index) << 16) | u32::from(thunk.ordinal);
        BigEndian::write_u32(&mut slot[0..4], thunk_record);
        let target_record = (RECORD_TYPE_THUNK_TARGET << 24)
            | (u32::from(library_index) << 16)
            | u32::from(thunk.ordinal);
        BigEndian::write_u32(&mut slot[4..8], target_record);
        BigEndian::write_u32(&mut slot[8..12], 0x7d69_03a6);
        BigEndian::write_u32(&mut slot[12..16], 0x4e80_0420);

        let iat_record = (u32::from(library_index) << 16) | u32::from(thunk.ordinal);
        iat.extend_from_slice(&iat_record.to_be_bytes());
        let slot_va = iat_va + (index * 4) as u32;
        by_library
            .get_mut(key)
            .expect("registered library")
            .records
            .extend_from_slice(&[slot_va, thunk.va]);
    }

    for (variable, key) in variables.iter().zip(&variable_keys) {
        let library_index = dense_library_indices[key];
        let slot = record_slot(sections, base, variable.va, VARIABLE_SIZE).ok_or_else(|| {
            XexLinkError::ImportSlotOutsideImage { va: variable.va }.into_report()
        })?;
        BigEndian::write_u32(
            slot,
            (u32::from(library_index) << 16) | u32::from(variable.ordinal),
        );
        by_library
            .get_mut(key)
            .expect("registered library")
            .records
            .push(variable.va);
    }

    let mut libraries = Vec::with_capacity(by_library.len());
    for (key, entry) in by_library {
        match key {
            LibraryKey::Builtin(index) => {
                let module = &LIBRARIES[index as usize];
                libraries.push(ImportLibrary {
                    name: module.name.to_string(),
                    digest: Sha1Hash::ZERO,
                    import_id: module.import_id,
                    version,
                    version_min,
                    records: entry.records,
                });
            }
            LibraryKey::Custom(_) => {
                let spec = entry.spec.expect("custom library spec");
                libraries.push(ImportLibrary {
                    name: spec.name,
                    digest: Sha1Hash::ZERO,
                    import_id: spec.import_id,
                    version: spec.version.unwrap_or(version),
                    version_min: spec.min_version.unwrap_or(version_min),
                    records: entry.records,
                });
            }
        }
    }

    Ok(DirectImports { libraries, iat })
}

/// Find the section byte range of a `size`-byte record at `va`.
fn record_slot(sections: &mut [pe::Section], base: u32, va: u32, size: usize) -> Option<&mut [u8]> {
    let section = sections.iter_mut().find(|section| {
        let start = base + section.rva;
        va >= start && va < start + section.virtual_size
    })?;

    let offset = (va - (base + section.rva)) as usize;

    section.data.get_mut(offset..offset + size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::DEFAULT_IMPORT_MIN_VERSION;
    use crate::manifest::DEFAULT_IMPORT_VERSION;

    const IAT_VA: u32 = 0x8203_0000;

    fn encode_descriptor(name: &str, import_id: u32, version: u32, min_version: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&IMPORT_LIBRARY_MAGIC.to_be_bytes());
        out.extend_from_slice(&import_id.to_be_bytes());
        out.extend_from_slice(&version.to_be_bytes());
        out.extend_from_slice(&min_version.to_be_bytes());
        out.extend_from_slice(&(name.len() as u32).to_be_bytes());
        out.extend_from_slice(name.as_bytes());
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }

    #[test]
    fn direct_imports_pair_iat_slots_with_loader_thunks() {
        let base = 0x8200_0000;
        let mut data = vec![0u8; THUNK_SIZE * 2];
        BigEndian::write_u32(&mut data[0..4], 0x0100_0003);
        BigEndian::write_u32(&mut data[THUNK_SIZE..THUNK_SIZE + 4], 0x0101_0033);
        let mut sections = vec![pe::Section {
            name: *b".xthunk\0",
            rva: 0x1_0000,
            virtual_size: data.len() as u32,
            data,
            characteristics: pe::SCN_CODE | pe::SCN_MEM_EXECUTE | pe::SCN_MEM_READ,
        }];
        let thunks = vec![
            Thunk {
                va: base + 0x1_0000,
                library: ImportLibraryRef::Builtin(0),
                ordinal: 3,
            },
            Thunk {
                va: base + 0x1_0000 + THUNK_SIZE as u32,
                library: ImportLibraryRef::Builtin(1),
                ordinal: 0x33,
            },
        ];

        let DirectImports {
            libraries: imports,
            iat,
        } = prepare_direct_imports(
            &thunks,
            &[],
            &mut sections,
            base,
            IAT_VA,
            DEFAULT_IMPORT_VERSION,
            DEFAULT_IMPORT_MIN_VERSION,
        )
        .unwrap();

        assert_eq!(iat, [0, 0, 0, 3, 0, 1, 0, 0x33]);
        assert_eq!(imports.len(), 2);
        assert_eq!(imports[0].records, [IAT_VA, base + 0x1_0000]);
        assert_eq!(
            imports[1].records,
            [IAT_VA + 4, base + 0x1_0000 + THUNK_SIZE as u32]
        );
        assert_eq!(
            &sections[0].data[4..16],
            &[
                0x02, 0, 0, 3, 0x7d, 0x69, 0x03, 0xa6, 0x4e, 0x80, 0x04, 0x20
            ]
        );
        assert_eq!(
            &sections[0].data[THUNK_SIZE + 4..THUNK_SIZE * 2],
            &[
                0x02, 0x01, 0, 0x33, 0x7d, 0x69, 0x03, 0xa6, 0x4e, 0x80, 0x04, 0x20
            ]
        );
    }

    #[test]
    fn sparse_import_libraries_use_dense_descriptor_indices() {
        let base = 0x8200_0000;
        let mut sections = vec![pe::Section {
            name: *b".xthunk\0",
            rva: 0x1_0000,
            virtual_size: THUNK_SIZE as u32,
            data: vec![0u8; THUNK_SIZE],
            characteristics: pe::SCN_CODE | pe::SCN_MEM_EXECUTE | pe::SCN_MEM_READ,
        }];
        let thunks = [Thunk {
            va: base + 0x1_0000,
            library: ImportLibraryRef::Builtin(1),
            ordinal: 0x33,
        }];

        let DirectImports {
            libraries: imports,
            iat,
        } = prepare_direct_imports(
            &thunks,
            &[],
            &mut sections,
            base,
            IAT_VA,
            DEFAULT_IMPORT_VERSION,
            DEFAULT_IMPORT_MIN_VERSION,
        )
        .unwrap();

        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0].name, "xam.xex");
        assert_eq!(iat, [0, 0, 0, 0x33]);
        assert_eq!(
            &sections[0].data[4..16],
            &[
                0x02, 0, 0, 0x33, 0x7d, 0x69, 0x03, 0xa6, 0x4e, 0x80, 0x04, 0x20
            ]
        );
        assert_eq!(&sections[0].data[..4], &[0x01, 0, 0, 0x33]);
    }

    #[test]
    fn data_imports_list_their_slots_with_dense_library_indices() {
        let base = 0x8200_0000;
        let mut thunk_data = vec![0u8; THUNK_SIZE];
        BigEndian::write_u32(&mut thunk_data[0..4], 0x0101_0033);
        let mut sections = vec![
            pe::Section {
                name: *b".xthunk\0",
                rva: 0x1_0000,
                virtual_size: THUNK_SIZE as u32,
                data: thunk_data,
                characteristics: pe::SCN_CODE | pe::SCN_MEM_EXECUTE | pe::SCN_MEM_READ,
            },
            pe::Section {
                name: *b".xvars\0\0",
                rva: 0x2_0000,
                virtual_size: 8,
                data: vec![0, 1, 0, 0x10, 0, 2, 0x01, 0x56],
                characteristics: pe::SCN_INITIALIZED_DATA | pe::SCN_MEM_READ | pe::SCN_MEM_WRITE,
            },
        ];
        let thunks = [Thunk {
            va: base + 0x1_0000,
            library: ImportLibraryRef::Builtin(1),
            ordinal: 0x33,
        }];
        let variables = [
            Variable {
                va: base + 0x2_0000,
                library: ImportLibraryRef::Builtin(1),
                ordinal: 0x10,
            },
            Variable {
                va: base + 0x2_0004,
                library: ImportLibraryRef::Builtin(2),
                ordinal: 0x156,
            },
        ];

        let imports = prepare_direct_imports(
            &thunks,
            &variables,
            &mut sections,
            base,
            IAT_VA,
            DEFAULT_IMPORT_VERSION,
            DEFAULT_IMPORT_MIN_VERSION,
        )
        .unwrap()
        .libraries;

        assert_eq!(imports.len(), 2);
        assert_eq!(imports[0].name, "xam.xex");
        assert_eq!(
            imports[0].records,
            [IAT_VA, base + 0x1_0000, base + 0x2_0000]
        );
        assert_eq!(imports[1].name, "xbdm.xex");
        assert_eq!(imports[1].records, [base + 0x2_0004]);
        assert_eq!(sections[1].data, [0, 0, 0, 0x10, 0, 1, 0x01, 0x56]);
    }

    #[test]
    fn custom_import_libraries_assign_dense_indices_and_versions() {
        let base = 0x8200_0000;
        let custom_version = Version {
            major: 1,
            minor: 2,
            build: 34,
            revision: 0,
        };
        let custom_min = Version {
            major: 1,
            minor: 0,
            build: 0,
            revision: 0,
        };
        let alpha = CustomImportLibrary {
            name: "alpha.xex".to_string(),
            import_id: 0x1111_2222,
            version: Some(custom_version),
            min_version: Some(custom_min),
        };
        let beta = CustomImportLibrary {
            name: "beta.xex".to_string(),
            import_id: 0x3333_4444,
            version: None,
            min_version: None,
        };
        let mut sections = vec![
            pe::Section {
                name: *b".xthunk\0",
                rva: 0x1_0000,
                virtual_size: (THUNK_SIZE * 2) as u32,
                data: vec![0u8; THUNK_SIZE * 2],
                characteristics: pe::SCN_CODE | pe::SCN_MEM_EXECUTE | pe::SCN_MEM_READ,
            },
            pe::Section {
                name: *b".xvars\0\0",
                rva: 0x2_0000,
                virtual_size: 4,
                data: vec![0u8; 4],
                characteristics: pe::SCN_INITIALIZED_DATA | pe::SCN_MEM_READ | pe::SCN_MEM_WRITE,
            },
        ];
        let thunks = [
            Thunk {
                va: base + 0x1_0000,
                library: ImportLibraryRef::Custom(beta.clone()),
                ordinal: 5,
            },
            Thunk {
                va: base + 0x1_0000 + THUNK_SIZE as u32,
                library: ImportLibraryRef::Builtin(0),
                ordinal: 3,
            },
        ];
        let variables = [Variable {
            va: base + 0x2_0000,
            library: ImportLibraryRef::Custom(alpha.clone()),
            ordinal: 9,
        }];

        let DirectImports { libraries, iat } = prepare_direct_imports(
            &thunks,
            &variables,
            &mut sections,
            base,
            IAT_VA,
            DEFAULT_IMPORT_VERSION,
            DEFAULT_IMPORT_MIN_VERSION,
        )
        .unwrap();

        assert_eq!(libraries.len(), 3);
        assert_eq!(libraries[0].name, "xboxkrnl.exe");
        assert_eq!(libraries[1].name, "alpha.xex");
        assert_eq!(libraries[1].import_id, 0x1111_2222);
        assert_eq!(libraries[1].version, custom_version);
        assert_eq!(libraries[1].version_min, custom_min);
        assert_eq!(libraries[1].records, [base + 0x2_0000]);
        assert_eq!(libraries[2].name, "beta.xex");
        assert_eq!(libraries[2].import_id, 0x3333_4444);
        assert_eq!(libraries[2].version, DEFAULT_IMPORT_VERSION);
        assert_eq!(libraries[2].version_min, DEFAULT_IMPORT_MIN_VERSION);
        assert_eq!(libraries[2].records, [IAT_VA, base + 0x1_0000]);
        assert_eq!(iat, [0, 2, 0, 5, 0, 0, 0, 3]);
        assert_eq!(sections[1].data, [0, 1, 0, 9]);
    }

    #[test]
    fn conflicting_custom_library_metadata_is_rejected() {
        let base = 0x8200_0000;
        let mut sections = vec![pe::Section {
            name: *b".xthunk\0",
            rva: 0x1_0000,
            virtual_size: (THUNK_SIZE * 2) as u32,
            data: vec![0u8; THUNK_SIZE * 2],
            characteristics: pe::SCN_CODE | pe::SCN_MEM_EXECUTE | pe::SCN_MEM_READ,
        }];
        let thunks = [
            Thunk {
                va: base + 0x1_0000,
                library: ImportLibraryRef::Custom(CustomImportLibrary {
                    name: "svc.xex".to_string(),
                    import_id: 0x1111_1111,
                    version: None,
                    min_version: None,
                }),
                ordinal: 1,
            },
            Thunk {
                va: base + 0x1_0000 + THUNK_SIZE as u32,
                library: ImportLibraryRef::Custom(CustomImportLibrary {
                    name: "svc.xex".to_string(),
                    import_id: 0x2222_2222,
                    version: None,
                    min_version: None,
                }),
                ordinal: 2,
            },
        ];

        let err = prepare_direct_imports(
            &thunks,
            &[],
            &mut sections,
            base,
            IAT_VA,
            DEFAULT_IMPORT_VERSION,
            DEFAULT_IMPORT_MIN_VERSION,
        )
        .unwrap_err();
        assert!(matches!(
            err.current_context(),
            XexLinkError::ConflictingImportLibrary { name } if name == "svc.xex"
        ));
    }

    #[test]
    fn custom_library_descriptor_round_trips_and_validates() {
        let ver = u32::from(Version {
            major: 1,
            minor: 0,
            build: 42,
            revision: 0,
        });
        let bytes = encode_descriptor("mod.xex", 0xdead_beef, ver, 0);
        let (parsed, size) = parse_import_library_descriptor(0x8205_0000, &bytes).unwrap();
        assert_eq!(size, bytes.len());
        assert_eq!(parsed.name, "mod.xex");
        assert_eq!(parsed.import_id, 0xdead_beef);
        assert_eq!(parsed.version, Some(Version::from(ver)));
        assert_eq!(parsed.min_version, None);

        let mut bad_magic = bytes.clone();
        bad_magic[0] = 0;
        let err = parse_import_library_descriptor(0x8205_0000, &bad_magic).unwrap_err();
        assert!(matches!(
            err.current_context(),
            XexLinkError::BadImportLibraryDescriptor { .. }
        ));
    }
}
