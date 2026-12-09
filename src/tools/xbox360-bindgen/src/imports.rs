//! The imports, custom import libraries, and hypercalls that the headers
//! annotate, read with libclang.

use std::collections::BTreeMap;
use std::path::Path;

use clang::Clang;
use clang::Entity;
use clang::EntityKind;
use clang::Index;
use clang::Type;
use clang::TypeKind;
use clang::diagnostic::Severity;

/// Library names of `XBOX360_IMPORT` and their index in the import
/// records, the position of the library in xex-link's `LIBRARIES`.
const LIBRARIES: [(&str, &str, u32); 3] = [
    ("xboxkrnl", "xboxkrnl.exe", 0),
    ("xam", "xam.xex", 1),
    ("xbdm", "xbdm.xex", 2),
];

const IMPORT_ANNOTATION: &str = "xbox360_import,";
const LIBRARY_ANNOTATION: &str = "xbox360_import_library,";
const HYPERCALL_ANNOTATION: &str = "xbox360_hypercall,";

pub struct Scanned {
    pub libraries: Vec<CustomLibrary>,
    pub imports: Vec<Import>,
    pub hypercalls: Vec<Hypercall>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomLibrary {
    pub ident: String,
    pub module_name: String,
    pub import_id: u32,
    pub version: u32,
    pub min_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ImportLibrary {
    Builtin(u32),
    Custom(String),
}

pub struct Import {
    pub name: String,
    pub library: ImportLibrary,
    pub ordinal: u16,
    pub kind: ImportKind,
}

pub struct Hypercall {
    pub name: String,
    pub number: u16,
    pub function: Function,
}

pub enum ImportKind {
    Function(Function),
    /// A data import slot, `__imp_<export>`.
    Variable,
}

impl Import {
    /// The import record for a built-in library: `type<<24 | library<<16 | ordinal`,
    /// type 1 for a function thunk and 0 for a data slot.
    pub fn builtin_record(&self) -> Option<u32> {
        let ImportLibrary::Builtin(library) = self.library else {
            return None;
        };
        let kind = match self.kind {
            ImportKind::Function(_) => 1,
            ImportKind::Variable => 0,
        };
        Some((kind << 24) | (library << 16) | u32::from(self.ordinal))
    }
}

pub struct Function {
    pub parameters: Vec<Scalar>,
    pub variadic: bool,
    pub result: Option<Scalar>,
    pub noreturn: bool,
}

/// A C argument or result, by how the calling conventions pass it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scalar {
    /// An integer, enum or pointer of 1, 2 or 4 bytes.
    Int {
        size: u8,
        signed: bool,
    },
    /// An 8-byte integer.
    Int64,
    Float,
    Double,
}

/// Every custom library, import, and hypercall declared in `header` or the
/// headers under `include` that it includes, sorted by name. Declarations
/// from base include directories outside `include` are ignored.
pub fn scan(header: &Path, include: &Path, arguments: &[String]) -> Result<Scanned, String> {
    let clang = Clang::new()?;
    let index = Index::new(&clang, false, false);
    let unit = index
        .parser(header)
        .arguments(arguments)
        .skip_function_bodies(true)
        .parse()
        .map_err(|error| format!("{}: {error}", header.display()))?;

    let mut failed = false;
    for diagnostic in unit.get_diagnostics() {
        if diagnostic.get_severity() >= Severity::Warning {
            eprintln!("{diagnostic}");
            failed = true;
        }
    }
    if failed {
        return Err(format!("{} does not compile cleanly", header.display()));
    }

    let children = unit.get_entity().get_children();

    // First pass: collect custom import libraries declared under `include` or
    // in base includes so extension headers can reference base-declared libs.
    let mut all_libraries = BTreeMap::<String, CustomLibrary>::new();
    let mut libraries_by_module = BTreeMap::<String, CustomLibrary>::new();
    let mut emitted_libraries = BTreeMap::<String, CustomLibrary>::new();
    for entity in &children {
        if entity.get_kind() != EntityKind::VarDecl {
            continue;
        }
        let Some(lib) = library_annotation(entity)? else {
            continue;
        };
        let location = describe(entity, include);
        if let Some(previous) = all_libraries.get(&lib.ident) {
            if previous != &lib {
                return Err(format!(
                    "{location}: import library `{}` is declared with conflicting metadata",
                    lib.ident
                ));
            }
        } else {
            all_libraries.insert(lib.ident.clone(), lib.clone());
        }
        let module_key = lib.module_name.to_ascii_lowercase();
        if let Some(previous) = libraries_by_module.get(&module_key) {
            if previous.import_id != lib.import_id
                || previous.version != lib.version
                || previous.min_version != lib.min_version
            {
                return Err(format!(
                    "{location}: module `{}` is declared with conflicting metadata",
                    lib.module_name
                ));
            }
        } else {
            libraries_by_module.insert(module_key, lib.clone());
        }
        if is_under_include(entity, include) {
            emitted_libraries.insert(lib.ident.clone(), lib);
        }
    }

    let mut imports = BTreeMap::<String, Import>::new();
    let mut ordinals = BTreeMap::<(ImportLibrary, u16), String>::new();
    let mut hypercalls = BTreeMap::<String, Hypercall>::new();
    let mut hypercall_numbers = BTreeMap::<u16, String>::new();

    for entity in &children {
        if !matches!(
            entity.get_kind(),
            EntityKind::FunctionDecl | EntityKind::VarDecl
        ) {
            continue;
        }
        if !is_under_include(entity, include) {
            continue;
        }
        let import_ann = import_annotation(entity, &all_libraries)?;
        let hypercall_ann = hypercall_annotation(entity)?;
        if import_ann.is_some() && hypercall_ann.is_some() {
            let name = entity.get_name().unwrap_or_default();
            let location = describe(entity, include);
            return Err(format!(
                "{location}: {name} cannot be both an import and a hypercall"
            ));
        }

        if let Some((library, ordinal)) = import_ann {
            let name = entity.get_name().ok_or("an import without a name")?;
            let location = describe(entity, include);
            let kind = match entity.get_kind() {
                EntityKind::FunctionDecl => ImportKind::Function(
                    function(entity).map_err(|error| format!("{location}: {name}: {error}"))?,
                ),
                _ => {
                    variable(entity, &name)
                        .map_err(|error| format!("{location}: {name}: {error}"))?;
                    ImportKind::Variable
                }
            };
            if let ImportLibrary::Custom(ident) = &library {
                if !emitted_libraries.contains_key(ident) {
                    emitted_libraries.insert(ident.clone(), all_libraries[ident].clone());
                }
            }
            let import = Import {
                name: name.clone(),
                library: library.clone(),
                ordinal,
                kind,
            };

            if let Some(previous) = imports.get(&name) {
                if (&previous.library, previous.ordinal) != (&library, ordinal) {
                    return Err(format!("{location}: {name} is declared with two ordinals"));
                }
                continue;
            }
            if let Some(other) = ordinals.insert((library, ordinal), name.clone()) {
                return Err(format!(
                    "{location}: {name} and {other} have the same ordinal {ordinal:#x}"
                ));
            }
            imports.insert(name, import);
        } else if let Some(number) = hypercall_ann {
            let name = entity.get_name().ok_or("a hypercall without a name")?;
            let location = describe(entity, include);
            if entity.get_kind() != EntityKind::FunctionDecl {
                return Err(format!("{location}: {name}: hypercall must be a function"));
            }
            let func = function(entity).map_err(|error| format!("{location}: {name}: {error}"))?;
            validate_hypercall(&func).map_err(|error| format!("{location}: {name}: {error}"))?;
            if let Some(previous) = hypercalls.get(&name) {
                if previous.number != number {
                    return Err(format!(
                        "{location}: {name} is declared with two hypercall numbers"
                    ));
                }
                continue;
            }
            if let Some(other) = hypercall_numbers.insert(number, name.clone()) {
                return Err(format!(
                    "{location}: {name} and {other} have the same hypercall number {number:#x}"
                ));
            }
            hypercalls.insert(
                name.clone(),
                Hypercall {
                    name,
                    number,
                    function: func,
                },
            );
        }
    }

    Ok(Scanned {
        libraries: emitted_libraries.into_values().collect(),
        imports: imports.into_values().collect(),
        hypercalls: hypercalls.into_values().collect(),
    })
}

fn is_under_include(entity: &Entity, include: &Path) -> bool {
    let Some(location) = entity.get_location() else {
        return false;
    };
    let Some(file) = location.get_file_location().file else {
        return false;
    };
    let path = file.get_path();
    let canonical = path.canonicalize().unwrap_or(path);
    canonical.starts_with(include)
}

fn describe(entity: &Entity, include: &Path) -> String {
    let Some(location) = entity.get_location() else {
        return "<unknown>".to_owned();
    };
    let location = location.get_file_location();
    let path = location
        .file
        .map(|file| file.get_path())
        .unwrap_or_default();
    let canonical = path.canonicalize().unwrap_or(path);
    let path = canonical.strip_prefix(include).unwrap_or(&canonical);
    format!("{}:{}", path.display(), location.line)
}

fn validate_hypercall(func: &Function) -> Result<(), String> {
    if func.variadic {
        return Err("hypercall cannot be variadic".to_owned());
    }
    if func.parameters.len() > 8 {
        return Err(format!(
            "hypercall takes at most 8 GPR arguments, got {}",
            func.parameters.len()
        ));
    }
    for (index, param) in func.parameters.iter().enumerate() {
        if matches!(param, Scalar::Float | Scalar::Double) {
            return Err(format!(
                "hypercall parameter {} cannot be floating-point",
                index + 1
            ));
        }
    }
    if matches!(func.result, Some(Scalar::Float | Scalar::Double)) {
        return Err("hypercall result cannot be floating-point".to_owned());
    }
    Ok(())
}

fn find_annotation(entity: &Entity, prefix: &str) -> Option<String> {
    entity
        .get_children()
        .into_iter()
        .filter(|child| child.get_kind() == EntityKind::AnnotateAttr)
        .filter_map(|child| child.get_name())
        .find(|text| text.starts_with(prefix))
}

fn parse_u32(text: &str) -> Result<u32, String> {
    let trimmed = text.trim();
    let stripped = trimmed
        .trim_end_matches(['u', 'U', 'l', 'L']);
    match stripped
        .strip_prefix("0x")
        .or_else(|| stripped.strip_prefix("0X"))
    {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => stripped.parse(),
    }
    .map_err(|_| format!("`{text}` is not a 32-bit integer"))
}

fn parse_u16(text: &str) -> Result<u16, String> {
    let value = parse_u32(text)?;
    u16::try_from(value).map_err(|_| format!("`{text}` is not a 16-bit integer"))
}

fn parse_library_annotation(text: &str) -> Result<CustomLibrary, String> {
    let parts: Vec<&str> = text[LIBRARY_ANNOTATION.len()..].split(',').collect();
    if parts.len() != 5 {
        return Err(format!("malformed library annotation `{text}`"));
    }
    let ident = parts[0].trim();
    if ident.is_empty()
        || !ident
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()))
    {
        return Err(format!("invalid import library identifier `{ident}`"));
    }
    if LIBRARIES.iter().any(|(name, _, _)| *name == ident) {
        return Err(format!(
            "custom import library `{ident}` collides with built-in library"
        ));
    }
    let module_name = parts[1].trim();
    if module_name.is_empty()
        || module_name.len() > 255
        || !module_name
            .bytes()
            .all(|b| (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\')
    {
        return Err(format!("invalid import library module name `{module_name}`"));
    }
    if LIBRARIES
        .iter()
        .any(|(_, builtin_mod, _)| builtin_mod.eq_ignore_ascii_case(module_name))
    {
        return Err(format!(
            "custom import library module `{module_name}` collides with built-in module"
        ));
    }
    let import_id = parse_u32(parts[2])?;
    let version = parse_u32(parts[3])?;
    let min_version = parse_u32(parts[4])?;
    Ok(CustomLibrary {
        ident: ident.to_owned(),
        module_name: module_name.to_owned(),
        import_id,
        version,
        min_version,
    })
}

fn library_annotation(entity: &Entity) -> Result<Option<CustomLibrary>, String> {
    let Some(text) = find_annotation(entity, LIBRARY_ANNOTATION) else {
        return Ok(None);
    };
    parse_library_annotation(&text).map(Some)
}

/// The library and ordinal of an `XBOX360_IMPORT` annotation.
fn import_annotation(
    entity: &Entity,
    custom_libraries: &BTreeMap<String, CustomLibrary>,
) -> Result<Option<(ImportLibrary, u16)>, String> {
    let Some(text) = find_annotation(entity, IMPORT_ANNOTATION) else {
        return Ok(None);
    };
    let (library_name, ordinal) = text[IMPORT_ANNOTATION.len()..]
        .split_once(',')
        .ok_or_else(|| format!("malformed annotation `{text}`"))?;
    let library_name = library_name.trim();
    let library = if let Some((_, _, index)) =
        LIBRARIES.iter().find(|(name, _, _)| *name == library_name)
    {
        ImportLibrary::Builtin(*index)
    } else if custom_libraries.contains_key(library_name) {
        ImportLibrary::Custom(library_name.to_owned())
    } else {
        return Err(format!("unknown import library `{library_name}`"));
    };
    let ordinal = parse_u16(ordinal)
        .map_err(|_| format!("ordinal `{ordinal}` is not a 16-bit number"))?;
    if ordinal == 0 {
        return Err("ordinal 0".to_owned());
    }
    Ok(Some((library, ordinal)))
}

fn hypercall_annotation(entity: &Entity) -> Result<Option<u16>, String> {
    let Some(text) = find_annotation(entity, HYPERCALL_ANNOTATION) else {
        return Ok(None);
    };
    let raw = &text[HYPERCALL_ANNOTATION.len()..];
    let number = parse_u16(raw)
        .map_err(|_| format!("hypercall number `{raw}` is not a 16-bit number"))?;
    if number > 0x7fff {
        return Err(format!(
            "hypercall number {number:#x} exceeds 15-bit immediate limit 0x7fff"
        ));
    }
    Ok(Some(number))
}

fn function(entity: &Entity) -> Result<Function, String> {
    let ty = entity.get_type().ok_or("no type")?;
    let parameters = ty
        .get_argument_types()
        .ok_or("no prototype")?
        .iter()
        .enumerate()
        .map(|(index, parameter)| {
            scalar(parameter).map_err(|error| format!("parameter {}: {error}", index + 1))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let result = ty.get_result_type().ok_or("no result type")?;
    let result = if result.get_canonical_type().get_kind() == TypeKind::Void {
        None
    } else {
        Some(scalar(&result).map_err(|error| format!("result: {error}"))?)
    };
    // libclang does not expose the attribute; the type names it.
    let noreturn = ty.get_display_name().contains("__attribute__((noreturn))");
    Ok(Function {
        parameters,
        variadic: ty.is_variadic(),
        result,
        noreturn,
    })
}

fn variable(entity: &Entity, name: &str) -> Result<(), String> {
    if !name.starts_with("__imp_") {
        return Err("a data import is declared as its slot, `__imp_<export>`".to_owned());
    }
    let ty = entity.get_type().ok_or("no type")?;
    if ty.get_canonical_type().get_kind() != TypeKind::Pointer {
        return Err("the slot of a data import holds a pointer to the export".to_owned());
    }
    Ok(())
}

fn scalar(ty: &Type) -> Result<Scalar, String> {
    let canonical = ty.get_canonical_type();
    let size = canonical
        .get_sizeof()
        .map_err(|error| format!("{}: {error:?}", ty.get_display_name()))?;
    let integer = |signed: bool| match size {
        1 | 2 | 4 => Ok(Scalar::Int {
            size: size as u8,
            signed,
        }),
        8 => Ok(Scalar::Int64),
        _ => Err(format!("{}: {size}-byte integer", ty.get_display_name())),
    };
    match canonical.get_kind() {
        TypeKind::Pointer | TypeKind::BlockPointer => integer(false),
        TypeKind::Bool => integer(false),
        TypeKind::Enum => {
            let declaration = canonical
                .get_declaration()
                .ok_or("enum without a declaration")?;
            let underlying = declaration
                .get_enum_underlying_type()
                .ok_or("enum without an underlying type")?;
            integer(underlying.is_signed_integer())
        }
        TypeKind::Float => Ok(Scalar::Float),
        TypeKind::Double => Ok(Scalar::Double),
        _ if canonical.is_signed_integer() => integer(true),
        _ if canonical.is_unsigned_integer() => integer(false),
        TypeKind::Record | TypeKind::ConstantArray => Err(format!(
            "{} passes by value; pass a pointer, or the integer of its size that the console ABI uses",
            ty.get_display_name()
        )),
        kind => Err(format!(
            "{}: unsupported type kind {kind:?}",
            ty.get_display_name()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_custom_library_annotation() {
        let parsed = parse_library_annotation(
            "xbox360_import_library,svc,svc.xex,0x12345678,0x10000000,0",
        )
        .unwrap();
        assert_eq!(
            parsed,
            CustomLibrary {
                ident: "svc".to_owned(),
                module_name: "svc.xex".to_owned(),
                import_id: 0x1234_5678,
                version: 0x1000_0000,
                min_version: 0,
            }
        );
    }

    #[test]
    fn rejects_builtin_name_as_custom_library() {
        assert!(
            parse_library_annotation("xbox360_import_library,xboxkrnl,xboxkrnl.exe,1,0,0")
                .is_err()
        );
        assert!(
            parse_library_annotation("xbox360_import_library,my_krnl,XBOXKRNL.EXE,1,0,0")
                .is_err()
        );
    }

    #[test]
    fn rejects_invalid_hypercall_signatures() {
        let nine_ints = Function {
            parameters: vec![
                Scalar::Int {
                    size: 4,
                    signed: false,
                };
                9
            ],
            variadic: false,
            result: None,
            noreturn: false,
        };
        assert!(validate_hypercall(&nine_ints).is_err());

        let float_param = Function {
            parameters: vec![Scalar::Float],
            variadic: false,
            result: None,
            noreturn: false,
        };
        assert!(validate_hypercall(&float_param).is_err());
    }
}
