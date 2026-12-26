//! Integration tests for the code chunkers. Ports assertions from
//! VectorFlow `tests/test_code_chunk.py` against `tests/test_data/code_samples/`.
//!
//! Chunk size is 768 tokens with 64 overlap (Python `CODE_CHUNK_SIZE=768`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use mcp_nano_lib::services::ingestion::code_chunker;
use mcp_nano_lib::services::ingestion::code_chunker::oversized::split_oversized_code_chunks;
use mcp_nano_lib::services::ingestion::types::{CodeChunk, CodeChunkKind};

use tree_sitter::Parser;

fn sample_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/test_data/code_samples")
}

fn sample(file: &str) -> PathBuf {
    sample_dir().join(file)
}

fn code_splitter() -> text_splitter::TextSplitter<tokenizers::Tokenizer> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("resources/models/arctic-embed-xs/tokenizer.json");
    let tok = tokenizers::Tokenizer::from_file(&path)
        .expect("arctic-embed-xs tokenizer required; run scripts/download-models.sh");
    let config = text_splitter::ChunkConfig::new(768)
        .with_sizer(tok)
        .with_overlap(64)
        .expect("chunk config");
    text_splitter::TextSplitter::new(config)
}

fn chunk_file(path: &Path, repo_name: &str) -> Vec<CodeChunk> {
    code_chunker::chunk_single_code_file(path, repo_name, None, &code_splitter(), 768)
}

fn sample_dependencies(
    file: &str,
    language: impl Into<tree_sitter::Language>,
    extract: fn(tree_sitter::Node<'_>, &[u8]) -> Vec<String>,
) -> Vec<String> {
    let bytes = std::fs::read(sample(file)).unwrap();
    let mut parser = Parser::new();
    parser.set_language(&language.into()).unwrap();
    let tree = parser.parse(&bytes, None).unwrap();
    extract(tree.root_node(), &bytes)
}

#[test]
fn c_and_cpp_extract_functions_around_a_deep_expression() {
    let source = format!(
        "int deep(int x) {{ return {}x; }}\nint after(void) {{ return 1; }}\n",
        "x + ".repeat(20_000)
    );
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            for language in [code_chunker::Language::C, code_chunker::Language::Cpp] {
                let mut parser = Parser::new();
                parser
                    .set_language(&language.tree_sitter_language())
                    .unwrap();
                let bytes = source.as_bytes();
                let tree = parser.parse(bytes, None).unwrap();
                let root = tree.root_node();
                assert!(!root.has_error());
                let chunks = language.extract_chunks(root, bytes, "deep.c", &[], None);
                let names: Vec<_> = chunks
                    .iter()
                    .filter_map(|chunk| match &chunk.kind {
                        CodeChunkKind::C(fields) => fields.function_name.as_deref(),
                        CodeChunkKind::Cpp(fields) => fields.function_name.as_deref(),
                        _ => None,
                    })
                    .collect();
                assert_eq!(names, ["deep", "after"]);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

fn sql_chunks(path: &Path) -> Vec<CodeChunk> {
    chunk_file(path, "test_repo")
        .into_iter()
        .filter(|c| matches!(c.kind, CodeChunkKind::Sql(_)))
        .collect()
}

fn sql_of_type<'a>(chunks: &'a [CodeChunk], stmt: &str) -> Vec<&'a CodeChunk> {
    chunks
        .iter()
        .filter(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.statement_type.as_deref() == Some(stmt)))
        .collect()
}

fn sql_obj_names(chunks: &[&CodeChunk]) -> HashSet<String> {
    chunks
        .iter()
        .filter_map(|c| match &c.kind {
            CodeChunkKind::Sql(f) => f.object_name.clone(),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Rust
// ---------------------------------------------------------------------------

#[test]
fn rust_extracts_dependencies_and_fmt_chunk() {
    let chunks = chunk_file(&sample("sample_rust.rs"), "test_repo");
    assert!(!chunks.is_empty());
    let fmt = chunks
        .iter()
        .find(|c| {
            matches!(&c.kind, CodeChunkKind::Rust(f)
                if f.class_name.as_deref() == Some("Wrapping<T>")
                    && (f.function_name.as_deref() == Some("fmt") || c.code.contains("fn fmt")))
        })
        .expect("missing fmt");
    let CodeChunkKind::Rust(f) = &fmt.kind else {
        panic!()
    };
    assert_eq!(f.class_name.as_deref(), Some("Wrapping<T>"));

    let deps = sample_dependencies(
        "sample_rust.rs",
        tree_sitter_rust::LANGUAGE,
        code_chunker::rust_lang::extract_dependencies,
    );
    assert_eq!(
        deps,
        vec![
            "crate::fmt".to_string(),
            "crate::ops::{\n    Add, AddAssign, BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Div, DivAssign,\n    Mul, MulAssign, Neg, Not, Rem, RemAssign, Shl, ShlAssign, Shr, ShrAssign, Sub, SubAssign,\n}".to_string(),
        ]
    );
}

#[test]
fn rust_struct_enum_trait_and_poco() {
    let chunks = chunk_file(&sample("sample_rust.rs"), "test_repo");
    let struct_chunk = chunks
        .iter()
        .find(|c| c.r#type == "struct_item" && matches!(&c.kind, CodeChunkKind::Rust(f) if f.class_name.as_deref() == Some("Wrapping")))
        .expect("struct Wrapping");
    assert!(struct_chunk.code.contains("pub struct Wrapping"));

    assert!(chunks.iter().any(|c| {
        c.r#type == "enum_item"
            && matches!(&c.kind, CodeChunkKind::Rust(f) if f.class_name.as_deref() == Some("ShiftDirection"))
            && c.code.contains("Left")
    }));
    assert!(chunks.iter().any(|c| {
        c.r#type == "trait_item"
            && matches!(&c.kind, CodeChunkKind::Rust(f) if f.class_name.as_deref() == Some("WrappingArith"))
            && c.code.contains("wrapping_add")
    }));

    let poco = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Rust(f) if f.class_name.as_deref() == Some("CustomerProfile")))
        .expect("CustomerProfile");
    for field in [
        "CustomerProfile",
        "first_name",
        "last_name",
        "age",
        "email",
        "is_active",
    ] {
        assert!(poco.code.contains(field), "missing {field}");
    }
    let embed = poco.chunk_embedding_text();
    assert!(embed.contains("CustomerProfile"));
    assert!(embed.contains("first_name"));
}

#[test]
fn rust_remainder_excludes_extracted_fn() {
    let chunks = chunk_file(&sample("sample_rust.rs"), "test_repo");
    let rem = chunks
        .iter()
        .find(|c| c.r#type == "file_remainder")
        .unwrap();
    assert!(!rem.code.contains("fn fmt"));
}

// ---------------------------------------------------------------------------
// C
// ---------------------------------------------------------------------------

#[test]
fn c_functions_params_deps_and_remainder() {
    let chunks = chunk_file(&sample("sample_c.c"), "test_repo");
    let names: HashSet<_> = chunks
        .iter()
        .filter_map(|c| match &c.kind {
            CodeChunkKind::C(f) => f.function_name.clone(),
            _ => None,
        })
        .collect();
    assert!(names.contains("__redisReaderSetError"));
    assert!(names.contains("string2ll"));
    assert!(names.contains("processItem"));

    let string2ll = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::C(f) if f.function_name.as_deref() == Some("string2ll")))
        .unwrap();
    let CodeChunkKind::C(f) = &string2ll.kind else {
        panic!()
    };
    let pnames: Vec<_> = f.parameters.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(&pnames[..3], &["s", "slen", "value"]);
    assert_eq!(f.return_type.as_deref(), Some("int"));

    let deps = sample_dependencies(
        "sample_c.c",
        tree_sitter_c::LANGUAGE,
        code_chunker::c::extract_dependencies,
    );
    assert_eq!(
        deps,
        vec![
            "fmacros.h",
            "string.h",
            "stdlib.h",
            "unistd.h",
            "strings.h",
            "assert.h",
            "errno.h",
            "ctype.h",
            "limits.h",
            "math.h",
            "alloc.h",
            "read.h",
            "sds.h",
            "win32.h",
        ]
    );

    let rem = chunks
        .iter()
        .find(|c| c.r#type == "file_remainder")
        .unwrap();
    assert!(rem.code.contains("REDIS_READER_STACK_SIZE"));
    assert!(!rem.code.contains("string2ll"));
}

#[test]
fn c_header_and_struct_in_remainder() {
    let chunks = chunk_file(&sample("sample_c.h"), "test_repo");
    assert!(chunks.iter().any(|c| {
        matches!(&c.kind, CodeChunkKind::C(f) if f.function_name.as_deref() == Some("sdslen"))
    }));
    let rem = chunks
        .iter()
        .find(|c| c.r#type == "file_remainder")
        .unwrap();
    assert!(rem.code.contains("struct __attribute__") || rem.code.contains("CustomerProfile"));
    assert!(rem.code.contains("CustomerProfile"));
    assert!(rem.code.contains("firstName"));
}

// ---------------------------------------------------------------------------
// C++
// ---------------------------------------------------------------------------

#[test]
fn cpp_functions_class_and_poco() {
    let chunks = chunk_file(&sample("sample_cpp.cpp"), "test_repo");
    let swap = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Cpp(f) if f.function_name.as_deref() == Some("swap")))
        .unwrap();
    let CodeChunkKind::Cpp(f) = &swap.kind else {
        panic!()
    };
    assert_eq!(f.class_name.as_deref(), Some("UUID"));
    assert_eq!(f.namespace.as_deref(), Some("Poco"));
    assert!(chunks.iter().any(|c| {
        matches!(&c.kind, CodeChunkKind::Cpp(f) if f.function_name.as_deref() == Some("toString"))
    }));

    let hdr = chunk_file(&sample("sample_cpp.hpp"), "test_repo");
    assert!(hdr.iter().any(|c| {
        matches!(&c.kind, CodeChunkKind::Cpp(f) if f.function_name.as_deref() == Some("flipBytes")
            && f.class_name.as_deref() == Some("ByteOrder")
            && f.namespace.as_deref() == Some("Poco"))
    }));
    assert!(hdr.iter().any(|c| {
        c.r#type == "class_specifier"
            && matches!(&c.kind, CodeChunkKind::Cpp(f) if f.class_name.as_deref() == Some("ByteOrder"))
    }));
    let poco = hdr
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Cpp(f) if f.class_name.as_deref() == Some("CustomerProfile")))
        .expect("CustomerProfile struct");
    assert_eq!(poco.r#type, "struct_specifier");
    for field in [
        "CustomerProfile",
        "firstName",
        "lastName",
        "age",
        "email",
        "isActive",
    ] {
        assert!(poco.code.contains(field));
    }
}

// ---------------------------------------------------------------------------
// Java
// ---------------------------------------------------------------------------

#[test]
fn java_methods_types_and_poco() {
    let chunks = chunk_file(&sample("sample_java.java"), "test_repo");
    let state = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Java(f) if f.function_name.as_deref() == Some("state") && f.class_name.as_deref() == Some("Assert")))
        .unwrap();
    let CodeChunkKind::Java(f) = &state.kind else {
        panic!()
    };
    assert_eq!(f.namespace.as_deref(), Some("com.example.demo"));
    assert!(chunks.iter().any(|c| c.r#type == "class_declaration"
        && matches!(&c.kind, CodeChunkKind::Java(f) if f.class_name.as_deref() == Some("Assert"))));
    assert!(chunks.iter().any(|c| c.r#type == "interface_declaration"
        && matches!(&c.kind, CodeChunkKind::Java(f) if f.class_name.as_deref() == Some("Validatable"))
        && c.code.contains("isValid")));
    assert!(chunks.iter().any(|c| c.r#type == "enum_declaration"
        && matches!(&c.kind, CodeChunkKind::Java(f) if f.class_name.as_deref() == Some("AssertionSeverity"))
        && c.code.contains("FATAL")));
    let poco = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Java(f) if f.class_name.as_deref() == Some("CustomerProfile")))
        .unwrap();
    for field in [
        "CustomerProfile",
        "firstName",
        "lastName",
        "age",
        "email",
        "active",
    ] {
        assert!(poco.code.contains(field));
    }
}

// ---------------------------------------------------------------------------
// JavaScript / TypeScript / React
// ---------------------------------------------------------------------------

#[test]
fn js_functions_class_method_and_remainder() {
    let chunks = chunk_file(&sample("sample_js.js"), "test_repo");
    for name in ["isBuffer", "forEach", "findKey", "merge"] {
        assert!(
            chunks.iter().any(|c| matches!(&c.kind, CodeChunkKind::JavaScript(f) if f.function_name.as_deref() == Some(name))),
            "missing {name}"
        );
    }
    let profile = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::JavaScript(f) if f.class_name.as_deref() == Some("CustomerProfile")))
        .expect("CustomerProfile");
    assert!(profile.code.contains("getFullName"));
    let rem = chunks
        .iter()
        .find(|c| c.r#type == "file_remainder")
        .unwrap();
    assert!(rem.code.contains("const {isArray}") || rem.code.contains("CustomerProfile"));
    assert!(!rem.code.contains("function merge"));
}

#[test]
fn ts_functions_types_and_poco_interface() {
    let chunks = chunk_file(&sample("sample_ts.ts"), "test_repo");
    for name in ["makeIssue", "addIssueToContext"] {
        assert!(chunks.iter().any(|c| {
            matches!(&c.kind, CodeChunkKind::TypeScript(f) if f.function_name.as_deref() == Some(name))
        }));
    }
    assert!(chunks.iter().any(|c| {
        matches!(&c.kind, CodeChunkKind::TypeScript(f) if f.class_name.as_deref() == Some("ParseStatus"))
            && c.code.contains("mergeArray")
    }));
    let make = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::TypeScript(f) if f.function_name.as_deref() == Some("makeIssue")))
        .unwrap();
    let CodeChunkKind::TypeScript(f) = &make.kind else {
        panic!()
    };
    assert_eq!(f.parameters.len(), 1);
    assert_eq!(f.return_type.as_deref(), Some("ZodIssue"));
    assert!(chunks.iter().any(|c| {
        c.r#type == "interface_declaration"
            && matches!(&c.kind, CodeChunkKind::TypeScript(f) if f.class_name.as_deref() == Some("ParseContext"))
    }));
    assert!(chunks.iter().any(|c| {
        c.r#type == "type_alias_declaration"
            && matches!(&c.kind, CodeChunkKind::TypeScript(f) if f.class_name.as_deref() == Some("ParseParams"))
    }));
    assert!(chunks.iter().any(|c| {
        c.r#type == "enum_declaration"
            && matches!(&c.kind, CodeChunkKind::TypeScript(f) if f.class_name.as_deref() == Some("ParseStatusCode"))
            && c.code.contains("Valid")
    }));
    let iface = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::TypeScript(f) if f.class_name.as_deref() == Some("CustomerProfile")))
        .unwrap();
    for field in [
        "CustomerProfile",
        "firstName",
        "lastName",
        "age",
        "email",
        "isActive",
    ] {
        assert!(iface.code.contains(field));
    }
}

#[test]
fn react_components_hooks_export_and_inner() {
    let chunks = chunk_file(&sample("sample_react.tsx"), "test_repo");
    let app = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::React(f) if f.component_name.as_deref() == Some("App")))
        .unwrap();
    let CodeChunkKind::React(f) = &app.kind else {
        panic!()
    };
    assert!(f.is_exported);
    assert_eq!(app.r#type, "functional_component");
    let layout = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::React(f) if f.component_name.as_deref() == Some("Layout")))
        .unwrap();
    let CodeChunkKind::React(lf) = &layout.kind else {
        panic!()
    };
    assert!(!lf.is_exported);
    assert!(chunks.iter().any(|c| {
        c.r#type == "hook"
            && matches!(&c.kind, CodeChunkKind::React(f) if f.component_name.as_deref() == Some("useWindowSize") && f.is_exported)
    }));

    let inner = chunk_file(&sample("sample_react_inner.tsx"), "test_repo");
    assert!(inner.iter().any(|c| {
        c.r#type == "function"
            && matches!(&c.kind, CodeChunkKind::React(f) if f.component_name.as_deref() == Some("helper"))
    }));
    assert!(inner.iter().any(|c| {
        c.r#type == "function"
            && matches!(&c.kind, CodeChunkKind::React(f) if f.component_name.as_deref() == Some("helper2"))
    }));
    assert!(inner.iter().all(|c| c.r#type != "file_remainder"));
}

// ---------------------------------------------------------------------------
// C#
// ---------------------------------------------------------------------------

#[test]
fn csharp_records_struct_enum_poco_and_modern() {
    let chunks = chunk_file(&sample("sample_csharp.cs"), "test_repo");
    assert!(chunks.iter().any(|c| matches!(&c.kind, CodeChunkKind::CSharp(f) if f.function_name.as_deref() == Some("Encode"))));
    assert!(chunks.iter().any(|c| matches!(&c.kind, CodeChunkKind::CSharp(f) if f.function_name.as_deref() == Some("Equals"))));

    let record = chunks
        .iter()
        .find(|c| {
            c.r#type == "record_declaration"
                && matches!(&c.kind, CodeChunkKind::CSharp(f) if f.class_name.as_deref() == Some("MaxDiscountLogItemSummary"))
        })
        .unwrap();
    let CodeChunkKind::CSharp(rf) = &record.kind else {
        panic!()
    };
    let props: HashSet<_> = rf.properties.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        props,
        HashSet::from([
            "ItemNumber",
            "PcatName",
            "TotalQuantity",
            "TotalDollarDiscount",
            "AvgDiscountPct",
        ])
    );

    let pos = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::CSharp(f) if f.class_name.as_deref() == Some("MaxDicount2")))
        .unwrap();
    let CodeChunkKind::CSharp(pf) = &pos.kind else {
        panic!()
    };
    assert!(pf.properties.iter().any(|p| p.r#type == "string"));
    assert!(pf.properties.iter().any(|p| p.r#type == "decimal"));

    assert!(chunks.iter().any(|c| {
        c.r#type == "struct_declaration"
            && matches!(&c.kind, CodeChunkKind::CSharp(f) if f.class_name.as_deref() == Some("JsonEncodedText"))
    }));
    assert!(chunks.iter().any(|c| {
        c.r#type == "enum_declaration"
            && matches!(&c.kind, CodeChunkKind::CSharp(f) if f.class_name.as_deref() == Some("JsonTokenType"))
    }));
    assert!(chunks.iter().any(|c| {
        c.r#type == "delegate_declaration"
            && matches!(&c.kind, CodeChunkKind::CSharp(f) if f.class_name.as_deref() == Some("JsonWriteCallback"))
    }));

    let poco = chunks
        .iter()
        .find(|c| {
            c.r#type == "class_declaration"
                && matches!(&c.kind, CodeChunkKind::CSharp(f) if f.class_name.as_deref() == Some("CustomerProfile"))
        })
        .unwrap();
    let CodeChunkKind::CSharp(cf) = &poco.kind else {
        panic!()
    };
    let prop_map: std::collections::HashMap<_, _> = cf
        .properties
        .iter()
        .map(|p| (p.name.as_str(), p.r#type.as_str()))
        .collect();
    assert_eq!(prop_map.get("FirstName"), Some(&"string"));
    assert_eq!(prop_map.get("Age"), Some(&"int"));
    assert_eq!(prop_map.get("IsActive"), Some(&"bool"));

    let modern = chunk_file(&sample("sample_csharp_modern.cs"), "test_repo");
    assert!(!modern.is_empty());
    let types: HashSet<_> = modern.iter().map(|c| c.r#type.as_str()).collect();
    assert!(types.contains("class_declaration"));
    assert!(types.contains("interface_declaration"));
    assert!(types.contains("record_declaration"));
    assert!(types.contains("enum_declaration"));
    assert!(modern.iter().any(|c| c.code.contains("CalculateTotal")));
    assert!(modern.iter().any(|c| c.code.contains("IsValid")));
    assert!(modern.iter().any(|c| matches!(&c.kind, CodeChunkKind::CSharp(f) if f.interface_name.as_deref() == Some("IOrderRepository"))));
}

// ---------------------------------------------------------------------------
// Python
// ---------------------------------------------------------------------------

#[test]
fn python_dependencies_exact_order() {
    let deps = sample_dependencies(
        "sample_python.py",
        tree_sitter_python::LANGUAGE,
        code_chunker::python::extract_dependencies,
    );
    assert_eq!(
        deps,
        vec![
            "__future__",
            "json",
            "os",
            "package.module",
            "collections.abc",
            "dataclasses",
            "typing",
            ".local_module",
            ".",
            "..sibling",
            "package",
        ]
    );
}

#[test]
fn python_functions_classes_signatures_and_remainder() {
    let chunks = chunk_file(&sample("sample_python.py"), "test_repo");
    assert!(chunks
        .iter()
        .all(|c| matches!(c.kind, CodeChunkKind::Python(_)) || c.r#type == "file_remainder"));
    for name in [
        "traced",
        "decorate",
        "identity",
        "describe",
        "fetch_records",
        "consume",
        "values",
        "stream_values",
        "yield_from_values",
        "callback",
        "__init__",
        "create",
        "parse",
        "label",
        "outer",
        "local",
        "format",
        "control_flow",
    ] {
        assert!(
            chunks.iter().any(|c| {
                matches!(&c.kind, CodeChunkKind::Python(f) if f.function_name.as_deref() == Some(name))
                    || c.code.contains(&format!("def {name}("))
            }),
            "missing {name}"
        );
    }
    assert!(chunks.iter().any(|c| matches!(&c.kind, CodeChunkKind::Python(f) if f.class_name.as_deref() == Some("Service"))));
    assert!(chunks.iter().any(|c| c.code.contains("class LocalFormatter")));

    let describe = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Python(f) if f.function_name.as_deref() == Some("describe")))
        .unwrap();
    let CodeChunkKind::Python(df) = &describe.kind else {
        panic!()
    };
    assert_eq!(
        df.parameters
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        vec!["item", "/", "count", "labels", "enabled", "options"]
    );
    assert_eq!(df.return_type.as_deref(), Some("dict[str, object]"));
    assert_eq!(df.decorators, vec!["@traced(\"sync\")"]);
    assert_eq!(
        describe.chunk_metadata()["parameters"],
        r#"item: Annotated[str, "display"], /, count: int = 1, *labels: str, enabled: bool = True, **options: object"#
    );

    let service = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Python(f) if f.class_name.as_deref() == Some("Service") && f.function_name.is_none() && !f.is_type_alias))
        .unwrap();
    let CodeChunkKind::Python(sf) = &service.kind else {
        panic!()
    };
    assert_eq!(sf.type_parameters.as_deref(), Some("[T]"));
    assert_eq!(sf.bases.as_deref(), Some("BaseService, metaclass=type"));
    let props: std::collections::HashMap<_, _> = sf
        .properties
        .iter()
        .map(|p| (p.name.as_str(), p.r#type.as_str()))
        .collect();
    assert_eq!(props.get("identifier"), Some(&"int"));
    assert_eq!(props.get("name"), Some(&"str"));
    assert_eq!(props.get("cache"), Some(&""));
    assert!(!props.contains_key("Alias"));
    assert!(service.code.contains("def __init__(self, name: str, /, *, active: bool = True) -> None:"));
    assert!(service.code.contains("self.active = active"));
    assert!(service.code.contains("def create(cls, raw: str) -> Service[str]:"));

    let values = chunks
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Python(f) if f.function_name.as_deref() == Some("values")))
        .unwrap();
    let CodeChunkKind::Python(vf) = &values.kind else {
        panic!()
    };
    assert!(vf.is_generator);

    let rem = chunks
        .iter()
        .find(|c| c.r#type == "file_remainder")
        .unwrap();
    assert!(matches!(rem.kind, CodeChunkKind::Python(_)));
    assert!(
        rem.code.contains("CONSTANT = \"module remainder\"")
            || rem.code.contains("CONSTANT = 'module remainder'")
            || rem.code.contains("module remainder")
    );
    assert!(rem.code.contains("match CONSTANT:"));
}

#[test]
fn python_realworld_sources() {
    let cases = [
        (
            "realworld_fastapi_api_key.py",
            "__call__",
            Some("APIKeyQuery"),
        ),
        ("realworld_httpx_auth.py", "async_auth_flow", Some("Auth")),
        (
            "realworld_pydantic_decorator.py",
            "validate_arguments",
            None,
        ),
    ];
    for (file, fn_name, class_name) in cases {
        let chunks = chunk_file(&sample(file), "real_world");
        assert!(
            chunks.iter().any(|c| {
                matches!(&c.kind, CodeChunkKind::Python(f)
                if (f.function_name.as_deref() == Some(fn_name)
                    || (class_name.is_some() && c.code.contains(&format!("def {fn_name}("))))
                && (class_name.is_none() || f.class_name.as_deref() == class_name))
            }),
            "{file}"
        );
    }
}

// ---------------------------------------------------------------------------
// SQL dialects
// ---------------------------------------------------------------------------

#[test]
fn sql_sample_core_statements() {
    let chunks = sql_chunks(&sample("sample_sql.sql"));
    assert!(chunks.len() >= 16);
    let tables = sql_of_type(&chunks, "CREATE TABLE");
    assert_eq!(tables.len(), 3);
    assert_eq!(
        sql_obj_names(&tables),
        HashSet::from(["customers".into(), "orders".into(), "order_items".into()])
    );
    let customers = tables
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("customers")))
        .unwrap();
    let CodeChunkKind::Sql(cf) = &customers.kind else {
        panic!()
    };
    assert_eq!(cf.schema_name.as_deref(), Some("dbo"));
    assert!(customers.code.contains("PRIMARY KEY"));

    assert_eq!(sql_of_type(&chunks, "CREATE VIEW").len(), 2);
    assert_eq!(sql_of_type(&chunks, "CREATE FUNCTION").len(), 1);
    assert_eq!(sql_of_type(&chunks, "CREATE TRIGGER").len(), 1);
    assert_eq!(sql_of_type(&chunks, "CREATE INDEX").len(), 2);
    assert_eq!(sql_of_type(&chunks, "CREATE SEQUENCE").len(), 1);
    let types: HashSet<_> = chunks
        .iter()
        .filter_map(|c| match &c.kind {
            CodeChunkKind::Sql(f) => f.statement_type.clone(),
            _ => None,
        })
        .collect();
    for t in ["INSERT", "SELECT", "UPDATE", "DELETE"] {
        assert!(types.contains(t), "missing {t}");
    }
}

#[test]
fn sql_sfa_schema_counts_and_metadata() {
    let chunks = sql_chunks(&sample("SFA_Schema.sql"));
    assert_eq!(chunks.len(), 61);
    assert_eq!(sql_of_type(&chunks, "CREATE TABLE").len(), 22);
    assert_eq!(sql_of_type(&chunks, "CREATE VIEW").len(), 24);
    assert_eq!(sql_of_type(&chunks, "CREATE PROCEDURE").len(), 4);
    assert_eq!(sql_of_type(&chunks, "ALTER TABLE").len(), 11);
    assert!(!chunks.iter().any(|c| {
        matches!(&c.kind, CodeChunkKind::Sql(f) if f.statement_type.as_deref().map(|s| s.eq_ignore_ascii_case("MERGE")).unwrap_or(false))
    }));
    for c in &chunks {
        let CodeChunkKind::Sql(f) = &c.kind else {
            panic!()
        };
        assert_eq!(f.database_name.as_deref(), Some("SFA"));
        assert_eq!(f.schema_name.as_deref(), Some("dbo"));
        assert!(!c.code.lines().any(|l| l.trim().eq_ignore_ascii_case("GO")));
        assert!(!c.code.to_uppercase().contains("SET ANSI_NULLS"));
    }
}

#[test]
fn sql_postgresql_oracle_sqlite_dialects() {
    let pg = sql_chunks(&sample("sample_postgresql.sql"));
    assert_eq!(pg.len(), 18);
    assert_eq!(sql_of_type(&pg, "CREATE EXTENSION").len(), 2);
    assert_eq!(sql_of_type(&pg, "CREATE TYPE").len(), 2);
    assert_eq!(sql_of_type(&pg, "CREATE TABLE").len(), 3);
    assert_eq!(sql_of_type(&pg, "CREATE POLICY").len(), 2);
    let funcs = sql_of_type(&pg, "CREATE OR REPLACE FUNCTION");
    assert_eq!(funcs.len(), 2);
    let audit = funcs
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("create_audit_trigger")))
        .unwrap();
    assert!(audit.code.ends_with("$fn$ LANGUAGE plpgsql;"));
    assert!(audit.code.contains("$body$"));

    let ora = sql_chunks(&sample("sample_oracle.sql"));
    assert_eq!(ora.len(), 17);
    assert_eq!(sql_of_type(&ora, "GRANT").len(), 3);
    assert_eq!(sql_of_type(&ora, "REVOKE").len(), 1);
    assert!(sql_of_type(&ora, "CREATE OR REPLACE PROCEDURE")[0]
        .code
        .ends_with("END generate_monthly_report;"));
    assert_eq!(sql_of_type(&ora, "CREATE TABLESPACE").len(), 1);
    assert_eq!(sql_of_type(&ora, "CREATE SEQUENCE").len(), 2);
    assert!(ora.iter().any(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.statement_type.as_deref() == Some("CREATE OR REPLACE PACKAGE"))));
    assert!(ora.iter().any(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.statement_type.as_deref() == Some("CREATE OR REPLACE PACKAGE BODY"))));
    for c in &ora {
        assert!(!c.code.lines().any(|l| l.trim() == "/"));
    }

    let lite = sql_chunks(&sample("sample_sqlite.sql"));
    assert_eq!(lite.len(), 24);
    assert_eq!(sql_of_type(&lite, "INSERT").len(), 6);
    assert_eq!(sql_of_type(&lite, "SELECT").len(), 2);
    assert!(sql_of_type(&lite, "CREATE TRIGGER")
        .iter()
        .all(|c| c.code.ends_with("END;")));
    assert_eq!(sql_of_type(&lite, "CREATE TABLE").len(), 6);
    assert_eq!(sql_of_type(&lite, "CREATE VIRTUAL TABLE").len(), 1);
    assert_eq!(sql_of_type(&lite, "CREATE TRIGGER").len(), 5);
    assert_eq!(sql_of_type(&lite, "CREATE INDEX").len(), 4);
    let analytics: Vec<_> = lite
        .iter()
        .filter(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.schema_name.as_deref() == Some("analytics")))
        .collect();
    assert_eq!(analytics.len(), 2);
}

// ---------------------------------------------------------------------------
// Pipeline / oversized / generic
// ---------------------------------------------------------------------------

#[test]
fn chunk_single_sets_repo_and_override() {
    let chunks = chunk_file(&sample("sample_js.js"), "test_repo");
    assert!(chunks
        .iter()
        .all(|c| c.repo_name == "test_repo" && c.file_name == "sample_js.js"));
    let overridden = code_chunker::chunk_single_code_file(
        &sample("sample_js.js"),
        "test_repo",
        Some("my_original.js"),
        &code_splitter(),
        768,
    );
    assert!(overridden.iter().all(|c| c.file_name == "my_original.js"));
}

#[test]
fn generic_fallback_and_oversized_split() {
    let chunks = chunk_file(&sample("sample_special_token.txt"), "test_repo");
    assert!(!chunks.is_empty());
    assert!(chunks
        .iter()
        .all(|c| matches!(c.kind, CodeChunkKind::Generic)));

    let big = CodeChunk::generic("orig-1", "my_repo", "big.py", "x = 1\n".repeat(2000));
    let split = split_oversized_code_chunks(vec![big], &code_splitter());
    assert!(split.len() > 1);
    assert!(split
        .iter()
        .all(|c| c.repo_name == "my_repo" && c.file_name == "big.py"));

    let small = CodeChunk::generic("small-1", "r", "f.py", "x = 1");
    let passthrough = split_oversized_code_chunks(vec![small], &code_splitter());
    assert_eq!(passthrough.len(), 1);
    assert_eq!(passthrough[0].id, "small-1");
}

// ---------------------------------------------------------------------------
// Chart.js fixture that previously hung/panicked mid zip ingest (file 585/1068)
// ---------------------------------------------------------------------------

#[test]
fn chartjs_radar_radius_indexable_chunks_without_panic() {
    let path = sample("chartjs_radar_radius_indexable.js");
    assert!(path.is_file(), "missing fixture {}", path.display());

    let code_chunks = chunk_file(&path, "Chart.js-4.5.1");
    assert!(
        !code_chunks.is_empty(),
        "expected at least one code chunk from chartjs fixture"
    );
    assert!(code_chunks.iter().all(|c| c.repo_name == "Chart.js-4.5.1"));
    assert!(code_chunks
        .iter()
        .all(|c| c.file_name == "chartjs_radar_radius_indexable.js"));

    let docs =
        code_chunker::chunk_file_to_documents(&path, "Chart.js-4.5.1", None, &code_splitter(), 768);
    assert!(!docs.is_empty(), "chunk_file_to_documents returned no docs");
    let joined: String = docs.iter().map(|d| d.content.as_str()).collect();
    assert!(joined.contains("radar"), "missing radar marker: {joined}");
    assert!(
        joined.contains("pointRadius"),
        "missing pointRadius marker: {joined}"
    );
    assert!(
        joined.contains("module.exports"),
        "missing module.exports marker: {joined}"
    );
}

#[test]
fn cpp_class_in_dot_h_header_gets_a_class_chunk_and_member_symbols() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessionimpl.h");
    std::fs::write(
        &path,
        "#pragma once\n\nnamespace BitTorrent\n{\n    class Session;\n    struct Options;\n    class SessionImpl final : public Session\n    {\n    public:\n        bool isRestored() const\n        {\n            return m_restored;\n        }\n    private:\n        bool m_restored = false;\n    };\n}\n",
    )
    .unwrap();
    let chunks = chunk_file(&path, "repo");

    let class_chunk = chunks
        .iter()
        .find(|c| c.r#type == "class_specifier")
        .expect("class chunk");
    assert_eq!(class_chunk.symbol().as_deref(), Some("SessionImpl"));
    assert!(
        chunks
            .iter()
            .all(|c| !matches!(c.symbol().as_deref(), Some("Session" | "Options"))),
        "forward declarations must not become chunks"
    );

    let cls = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("SessionImpl"))
        .expect("SessionImpl class chunk");
    assert!(cls.code.contains("isRestored"));
}

// ---------------------------------------------------------------------------
// Constructs found by probing every language (records, exports, namespaces,
// React memo/hooks, SQL dialects, pointer returns, typed parameters)
// ---------------------------------------------------------------------------

fn chunk_src(file: &str, src: &str) -> Vec<CodeChunk> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(file);
    std::fs::write(&path, src).unwrap();
    chunk_file(&path, "probe")
}

#[test]
fn java_record_is_a_type_chunk_with_components() {
    let chunks = chunk_src(
        "A.java",
        "package com.example;\npublic record Point(int x, int y) { public int sum() { return x + y; } }\n",
    );
    let record = chunks
        .iter()
        .find(|c| c.r#type == "record_declaration")
        .expect("record chunk");
    assert_eq!(record.symbol().as_deref(), Some("Point"));
    assert!(record.chunk_metadata()["parameters"]
        .as_str()
        .unwrap()
        .contains("x"));
    assert!(record.code.contains("public int sum() { return x + y; }"));
    assert!(chunks.iter().all(|c| c.symbol().as_deref() != Some("sum")));
}

#[test]
fn csharp_async_generic_return_type() {
    let chunks = chunk_src(
        "a.cs",
        "using System.Collections.Generic;\npublic class Repository<T> where T : class { public async Task<T> GetAsync(int id) { return await Task.FromResult<T>(default); } }\n",
    );
    let repo = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("Repository"))
        .expect("Repository");
    assert!(repo.code.contains("Task<T> GetAsync(int id)"));
}

#[test]
fn js_exports_do_not_leave_bare_export_remainder() {
    let chunks = chunk_src(
        "a.js",
        "export const fetchUser = async (id) => { return id; };\nexport async function loadAll(ids) { return ids; }\n",
    );
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("fetchUser")));
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("loadAll")));
    assert!(!chunks.iter().any(|c| c.code.trim() == "export"));
}

#[test]
fn ts_namespace_chunk_and_inner_function() {
    let chunks = chunk_src(
        "a.ts",
        "export namespace Utils { export function helper(x: number): number { return x; } }\n",
    );
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("Utils")));
    let helper = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("helper"))
        .expect("helper");
    assert_eq!(helper.qualified_symbol().as_deref(), Some("Utils.helper"));
}

#[test]
fn react_class_memo_and_hook_components() {
    let chunks = chunk_src(
        "a.tsx",
        "import React from \"react\";\nexport class Legacy extends React.Component { render() { return <div/>; } }\nexport const MemoCard = React.memo(function MemoCard({title}) { return <div>{title}</div>; });\nexport const useThing = () => { const [v, setV] = React.useState(0); return v; };\n",
    );
    for name in ["Legacy", "MemoCard", "useThing"] {
        assert!(
            chunks.iter().any(|c| c.symbol().as_deref() == Some(name)),
            "missing {name}"
        );
    }
    let hook = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("useThing"))
        .unwrap();
    assert!(hook.chunk_embedding_text().contains("useState"));
}

#[test]
fn sql_mysql_backticks_and_select_object() {
    let chunks = sql_chunks(&sample("sample_mysql.sql"));
    let select = sql_of_type(&chunks, "SELECT");
    assert_eq!(select.len(), 1);
    assert_eq!(sql_obj_names(&select), HashSet::from(["users".to_string()]));
    assert!(chunks.iter().all(|c| !matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref().is_some_and(|n| n.contains('`')))));
}

#[test]
fn sql_tsql_select_update_delete_objects_and_per_statement_deps() {
    let chunks = sql_chunks(&sample("sample_tsql.sql"));
    assert_eq!(
        sql_obj_names(&sql_of_type(&chunks, "SELECT")),
        HashSet::from(["Employees".to_string()])
    );
    assert_eq!(
        sql_obj_names(&sql_of_type(&chunks, "UPDATE")),
        HashSet::from(["Employees".to_string()])
    );
    assert_eq!(
        sql_obj_names(&sql_of_type(&chunks, "DELETE")),
        HashSet::from(["Employees".to_string()])
    );
    // Only the CREATE TABLE with a REFERENCES clause depends on Departments.
    assert!(
        chunks
            .iter()
            .filter(|c| c.dependencies.contains(&"dbo.Departments".to_string()))
            .count()
            == 1
    );
}

#[test]
fn rust_type_alias_and_self_parameter() {
    let chunks = chunk_src(
        "a.rs",
        "pub type Meters = f64;\npub struct MyType;\nimpl MyType { pub fn greet(&self) -> String { \"hi\".into() } }\n",
    );
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("Meters")));
    let impl_chunk = chunks
        .iter()
        .find(|c| c.r#type == "impl_item" && c.symbol().as_deref() == Some("MyType"))
        .expect("impl MyType");
    assert!(impl_chunk.code.contains("fn greet(&self) -> String"));
    let chunks = chunk_src("a.rs", "impl A { fn change(&mut self) {} }");
    let impl_a = chunks
        .iter()
        .find(|c| c.r#type == "impl_item" && c.symbol().as_deref() == Some("A"))
        .expect("impl A");
    assert!(impl_a.code.contains("fn change(&mut self)"));
}

#[test]
fn react_memo_uses_first_argument_and_only_collects_hooks() {
    let chunks = chunk_src(
        "card.tsx",
        r#"
        import React from "react";
        export const Card = React.memo(() => {
            React.useState(1);
            api.user();
            return <div/>;
        }, function equal(a, b) { return a === b; });
        const username = () => "a";
        class Other extends ComponentFactory {}
    "#,
    );
    let card = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("Card"))
        .unwrap();
    assert_eq!(card.chunk_metadata()["hooks_used"], "useState");
    assert!(!chunks.iter().any(|c| c.symbol().as_deref() == Some("username")));
    assert!(chunks.iter().any(|c| c.symbol().as_deref() == Some("Other")));
}

#[test]
fn sql_routines_keep_exact_boundaries() {
    let first = "CREATE FUNCTION f() RETURNS int AS $fn1$ SELECT 1 $fn1$ LANGUAGE SQL;";
    let second = "CREATE PROCEDURE p() BEGIN\nCREATE TABLE tmp (n int);\nSELECT CASE WHEN 1=1 THEN 'END' ELSE 'x' END;\nINSERT INTO tmp VALUES (2);\nEND;";
    let chunks = chunk_src(
        "a.sql",
        &format!("{first}\nSELECT * FROM before_p;\n{second}\nSELECT * FROM after_p;"),
    );
    assert_eq!(sql_of_type(&chunks, "CREATE FUNCTION")[0].code, first);
    assert_eq!(sql_of_type(&chunks, "CREATE PROCEDURE")[0].code, second);
    assert_eq!(
        sql_obj_names(&sql_of_type(&chunks, "SELECT")),
        HashSet::from(["before_p".into(), "after_p".into()])
    );
    assert_eq!(chunks.len(), 4);
}

#[test]
fn c_pointer_return_type() {
    let chunks = chunk_src("a.c", "int *alloc_array(int n) { return 0; }\n");
    let f = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("alloc_array"))
        .unwrap();
    assert_eq!(f.chunk_metadata()["return_type"].as_str().unwrap(), "int*");
}

#[test]
fn cpp_operator_name_and_reference_return() {
    let chunks = chunk_src(
        "a.cpp",
        "class Counter { public: Counter& operator++() { return *this; } };\n",
    );
    let cls = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("Counter"))
        .expect("Counter");
    assert!(cls.code.contains("Counter& operator++()"));
    let chunks = chunk_src("move.cpp", "Widget&& take() { return std::move(value); }");
    let take = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("take"))
        .unwrap();
    assert_eq!(take.chunk_metadata()["return_type"], "Widget&&");
}

#[test]
fn python_typed_parameter_metadata() {
    let chunks = chunk_src(
        "a.py",
        "from dataclasses import dataclass\n@dataclass\nclass User:\n    name: str\n    async def fetch(self, key: str) -> dict[str, object]: return {}\n",
    );
    let user = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("User"))
        .expect("User");
    assert!(user.code.contains("key: str"));
    assert!(user.code.contains("async def fetch"));
}

// ---------------------------------------------------------------------------
// Real-world files downloaded from GitHub (serde, redis, fmt, junit, axios,
// redux-toolkit, react-redux, dotnet/runtime, requests, postgres)
// ---------------------------------------------------------------------------

#[test]
fn realworld_serde_de_mod_traits_and_impls() {
    let chunks = chunk_file(&sample("realworld_serde_de_mod.rs"), "realworld");
    assert!(
        chunks.len() > 20,
        "expected many chunks, got {}",
        chunks.len()
    );
    for name in [
        "Deserialize",
        "DeserializeOwned",
        "DeserializeSeed",
        "Unexpected",
    ] {
        assert!(
            chunks.iter().any(|c| c.symbol().as_deref() == Some(name)),
            "missing {name}"
        );
    }
    let deserialize_trait = chunks
        .iter()
        .find(|c| c.r#type == "trait_item" && c.symbol().as_deref() == Some("Deserialize"))
        .expect("Deserialize trait");
    assert!(deserialize_trait.keep_whole);
    assert!(deserialize_trait.code.contains("fn deserialize_in_place"));
}

#[test]
fn realworld_redis_adlist_c_functions() {
    let chunks = chunk_file(&sample("realworld_redis_adlist.c"), "realworld");
    let create = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("listCreate"))
        .expect("listCreate");
    assert_eq!(
        create.chunk_metadata()["return_type"].as_str().unwrap(),
        "list*"
    );
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("listInsertNode")));
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("listInitIterator")));
    assert!(chunks
        .iter()
        .all(|c| c.dependencies.contains(&"adlist.h".to_string())));
}

#[test]
fn realworld_fmt_os_cpp_classes_and_members() {
    let chunks = chunk_file(&sample("realworld_fmt_os.cc"), "realworld");
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("system_message")));
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("utf8_system_category")));
    let cat = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("utf8_system_category"))
        .expect("utf8_system_category");
    assert!(cat.code.contains("name()"));
}

#[test]
fn realworld_junit_test_annotation() {
    let chunks = chunk_file(&sample("realworld_junit_Test.java"), "realworld");
    let ann = chunks
        .iter()
        .find(|c| c.r#type == "annotation_type_declaration")
        .expect("annotation_type_declaration chunk");
    assert_eq!(ann.symbol().as_deref(), Some("Test"));
    assert_eq!(
        ann.chunk_metadata()["namespace"].as_str().unwrap(),
        "org.junit.jupiter.api"
    );
}

#[test]
fn class_outlines_across_python_csharp_ts_js_java_and_cpp() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Python: method-only class with docstring + many methods (like MatrixRepository)
    let py_path = dir.path().join("matrix_repo.py");
    let mut py_src = String::from(
        "class MatrixRepository:\n    \"\"\"Persists watchlists, alerts, and dashboards.\"\"\"\n\n    def __init__(self, session: Session) -> None:\n        self._session = session\n\n",
    );
    for i in 0..45 {
        py_src.push_str(&format!(
            "    def query_item_{i}(self, item_id: int) -> dict | None:\n        record = self._session.get({i})\n        if record is None:\n            return None\n        return record.to_dict()\n\n"
        ));
    }
    std::fs::write(&py_path, py_src).unwrap();
    let py_chunks = chunk_file(&py_path, "test_repo");
    let py_cls = py_chunks
        .iter()
        .find(|c| {
            c.r#type == "class_definition"
                && matches!(&c.kind, CodeChunkKind::Python(f) if f.class_name.as_deref() == Some("MatrixRepository"))
        })
        .expect("MatrixRepository class chunk");
    assert!(py_cls.code.contains("Persists watchlists, alerts, and dashboards."));
    assert!(py_cls.code.contains("def __init__(self, session: Session) -> None:"));
    assert!(py_cls.code.contains("self._session = session"));
    assert!(py_cls.code.contains("def query_item_0(self, item_id: int) -> dict | None: ..."));
    assert!(py_cls.code.contains("# ... (+"));
    assert!(!py_cls.code.contains("record.to_dict()"));

    // 2. C#: small service class is kept verbatim with constructor + method body
    let cs_path = dir.path().join("PimCoreManager.cs");
    std::fs::write(
        &cs_path,
        "public class PimCoreManager : IPimCoreManager {\n\
             private readonly IDbContext _db;\n\
             public PimCoreManager(IDbContext db) { _db = db; }\n\
             public Task<string> GetProductAsync(int id) { return _db.Find(id); }\n\
         }\n",
    )
    .unwrap();
    let cs_chunks = chunk_file(&cs_path, "test_repo");
    let cs_cls = cs_chunks
        .iter()
        .find(|c| c.r#type == "class_declaration")
        .expect("C# class chunk");
    assert!(cs_cls.code.contains("private readonly IDbContext _db;"));
    assert!(cs_cls.code.contains("public PimCoreManager(IDbContext db) { _db = db; }"));
    assert!(cs_cls.code.contains("_db.Find(id)"));

    // 3. TypeScript: small class is kept verbatim
    let ts_path = dir.path().join("user_service.ts");
    std::fs::write(
        &ts_path,
        "export class UserService {\n\
             private readonly client: AuthClient;\n\
             constructor(client: AuthClient) { this.client = client; }\n\
             async fetchUser(id: string): Promise<User> { return this.client.get(id); }\n\
         }\n",
    )
    .unwrap();
    let ts_chunks = chunk_file(&ts_path, "test_repo");
    let ts_cls = ts_chunks
        .iter()
        .find(|c| {
            c.r#type == "class_declaration"
                && matches!(&c.kind, CodeChunkKind::TypeScript(f) if f.class_name.as_deref() == Some("UserService"))
        })
        .expect("TS class_declaration chunk");
    assert!(ts_cls.code.contains("private readonly client: AuthClient;"));
    assert!(ts_cls.code.contains("constructor(client: AuthClient) { this.client = client; }"));
    assert!(ts_cls.code.contains("this.client.get(id)"));

    // 4. Java: small class is kept verbatim
    let java_path = dir.path().join("OrderRepo.java");
    std::fs::write(
        &java_path,
        "public class OrderRepo {\n\
             private final Db db;\n\
             public OrderRepo(Db db) { this.db = db; }\n\
             public Order findById(long id) { return db.query(id); }\n\
         }\n",
    )
    .unwrap();
    let java_chunks = chunk_file(&java_path, "test_repo");
    let java_cls = java_chunks
        .iter()
        .find(|c| c.r#type == "class_declaration")
        .expect("Java class_declaration chunk");
    assert!(java_cls.code.contains("private final Db db;"));
    assert!(java_cls.code.contains("public OrderRepo(Db db) { this.db = db; }"));
    assert!(java_cls.code.contains("db.query(id)"));

    // 5. C++: small class is kept verbatim
    let cpp_path = dir.path().join("cache.hpp");
    std::fs::write(
        &cpp_path,
        "class Cache {\n\
         public:\n\
             int capacity;\n\
             int get(int key) { return key * 2; }\n\
         };\n",
    )
    .unwrap();
    let cpp_chunks = chunk_file(&cpp_path, "test_repo");
    let cpp_cls = cpp_chunks
        .iter()
        .find(|c| c.r#type == "class_specifier")
        .expect("C++ class_specifier chunk");
    assert!(cpp_cls.code.contains("int capacity;"));
    assert!(cpp_cls.code.contains("return key * 2"));
}

#[test]
fn realworld_axios_class_methods() {
    let chunks = chunk_file(&sample("realworld_axios_Axios.js"), "realworld");
    let request = chunks
        .iter()
        .find(|c| c.qualified_symbol().as_deref() == Some("Axios.request"))
        .expect("Axios.request");
    assert!(request.chunk_embedding_text().contains("request"));
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("generateHTTPMethod")));
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("isHeadersBucket")));
}

#[test]
fn realworld_toolkit_create_slice_types() {
    let chunks = chunk_file(&sample("realworld_toolkit_createSlice.ts"), "realworld");
    for name in [
        "Slice",
        "CreateSliceOptions",
        "ReducerType",
        "InjectIntoConfig",
    ] {
        assert!(
            chunks.iter().any(|c| c.symbol().as_deref() == Some(name)),
            "missing {name}"
        );
    }
    assert!(chunks.len() > 20);
}

#[test]
fn realworld_react_redux_connect_component() {
    let chunks = chunk_file(&sample("realworld_reactredux_connect.tsx"), "realworld");
    let connect = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("ConnectFunction"))
        .expect("ConnectFunction");
    assert!(
        connect.chunk_embedding_text().contains("useMemo"),
        "{}",
        connect.chunk_embedding_text()
    );
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("useIsomorphicLayoutEffectWithArgs")));
}

#[test]
fn realworld_dotnet_list_methods() {
    let chunks = chunk_file(&sample("realworld_dotnet_List.cs"), "realworld");
    let add = chunks
        .iter()
        .find(|c| c.qualified_symbol().as_deref() == Some("List.Add"))
        .expect("List.Add");
    assert_eq!(
        add.chunk_metadata()["return_type"].as_str().unwrap(),
        "void"
    );
    assert!(chunks
        .iter()
        .any(|c| c.qualified_symbol().as_deref() == Some("List.BinarySearch")));
    assert!(chunks.iter().any(|c| {
        c.r#type == "class_declaration"
            && c.symbol().as_deref() == Some("List")
            && c.code.contains("AsReadOnly")
    }));
}

#[test]
fn realworld_requests_models_python() {
    let chunks = chunk_file(&sample("realworld_requests_models.py"), "realworld");
    assert!(chunks
        .iter()
        .any(|c| c.symbol().as_deref() == Some("Request")));
    let mixin = chunks
        .iter()
        .find(|c| c.symbol().as_deref() == Some("RequestHooksMixin"))
        .expect("RequestHooksMixin");
    assert!(mixin.code.contains("def register_hook"));
    assert!(mixin.code.contains("event: str"));
}

#[test]
fn realworld_postgres_select_sql_statements() {
    let chunks = sql_chunks(&sample("realworld_postgres_select.sql"));
    assert!(
        chunks.len() > 20,
        "expected many SQL chunks, got {}",
        chunks.len()
    );
    let selects = sql_of_type(&chunks, "SELECT");
    assert!(selects.iter().any(
        |c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("onek"))
    ));
    assert!(selects.iter().any(
        |c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("person"))
    ));
    assert!(chunks.iter().all(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref().is_none_or(|n| !n.contains('*') && !n.contains('`')))));
}

#[test]
fn realworld_pg_create_procedure_procedures_and_functions() {
    let chunks = sql_chunks(&sample("realworld_pg_create_procedure.sql"));
    assert_eq!(sql_of_type(&chunks, "CREATE FUNCTION").len(), 1);
    assert_eq!(sql_of_type(&chunks, "CREATE PROCEDURE").len(), 22);
    assert_eq!(sql_of_type(&chunks, "CREATE OR REPLACE PROCEDURE").len(), 1);
    let procs = sql_of_type(&chunks, "CREATE PROCEDURE");
    assert!(procs
        .iter()
        .all(|p| p.code.ends_with("$$;") || p.code.ends_with("END;")));
    assert!(procs.iter().any(|p| p.code.contains("b[1] + b[2]")));
    assert!(procs.iter().any(
        |c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("ptest1"))
    ));
    let funcs = sql_of_type(&chunks, "CREATE FUNCTION");
    let func = funcs
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("cp_testfunc1")))
        .unwrap();
    assert!(func.code.ends_with("$$ SELECT a $$;"));
}

#[test]
fn realworld_tsql_procedures_and_functions() {
    let chunks = sql_chunks(&sample("realworld_tsql_procs.sql"));
    assert_eq!(chunks.len(), 3);
    let procs = sql_of_type(&chunks, "CREATE PROCEDURE");
    assert_eq!(procs.len(), 2);
    assert!(procs.iter().any(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("SearchForStockItems") && f.schema_name.as_deref() == Some("Website"))));
    assert!(procs.iter().any(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("InsertCustomerOrders") && f.schema_name.as_deref() == Some("Website"))));
    // Bodies stay attached to their headers through the matching END.
    assert!(procs.iter().all(|c| c.code.trim_end().ends_with("END;")));
    let funcs = sql_of_type(&chunks, "CREATE FUNCTION");
    assert_eq!(funcs.len(), 1);
    assert!(
        matches!(&funcs[0].kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("CalculateCustomerPrice") && f.schema_name.as_deref() == Some("Website"))
    );
    assert!(funcs[0].code.trim_end().ends_with("END;"));
}

#[test]
fn realworld_mysql_procedures_and_functions() {
    let chunks = sql_chunks(&sample("realworld_mysql_procs.sql"));
    assert_eq!(sql_of_type(&chunks, "CREATE PROCEDURE").len(), 4);
    assert_eq!(sql_of_type(&chunks, "CREATE OR REPLACE PROCEDURE").len(), 2);
    assert_eq!(sql_of_type(&chunks, "CREATE FUNCTION").len(), 5);
    assert_eq!(sql_of_type(&chunks, "CREATE OR REPLACE FUNCTION").len(), 4);
    assert!(sql_of_type(&chunks, "CREATE FUNCTION")
        .iter()
        .all(|f| f.code.ends_with(';') && !f.code.contains("SELECT")));
    assert!(sql_of_type(&chunks, "SELECT")
        .iter()
        .any(|c| c.code.contains("f1('world')")));
    let procs = sql_of_type(&chunks, "CREATE PROCEDURE");
    let proc1 = procs
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("proc1")))
        .unwrap();
    assert!(proc1.code.contains("BEGIN"));
    assert!(proc1.code.contains("END"));
}

#[test]
fn realworld_oracle_plsql_packages_and_type_bodies() {
    let chunks = sql_chunks(&sample("realworld_oracle_plsql.sql"));
    assert_eq!(chunks.len(), 11);
    assert_eq!(sql_of_type(&chunks, "SELECT").len(), 2);
    let procs = sql_of_type(&chunks, "CREATE OR REPLACE PROCEDURE");
    assert_eq!(procs.len(), 1);
    assert!(procs[0].code.contains("v_st.next_token()"));
    assert!(procs[0].code.ends_with("end;"));
    assert_eq!(sql_of_type(&chunks, "CREATE OR REPLACE PACKAGE").len(), 1);
    assert_eq!(
        sql_of_type(&chunks, "CREATE OR REPLACE PACKAGE BODY").len(),
        1
    );
    assert!(sql_of_type(&chunks, "CREATE TYPE").len() >= 4);
    assert!(sql_of_type(&chunks, "CREATE OR REPLACE TYPE BODY").len() >= 2);
    let pkgs = sql_of_type(&chunks, "CREATE OR REPLACE PACKAGE");
    let pkg = pkgs
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.object_name.as_deref() == Some("randomizer")))
        .unwrap();
    assert!(pkg.code.contains("randomizer"));
}

#[test]
fn review_regression_sql_csharp_java_cpp_react_js_python_chunkers() {
    let dir = tempfile::tempdir().unwrap();

    // SQL: ALTER SEQUENCE, DROP DATABASE, CREATE OR REPLACE VIEW, brackets, END label, schema-separated ALTER TABLE, DML symbol=None
    let sql_path = dir.path().join("review.sql");
    std::fs::write(
        &sql_path,
        "ALTER SEQUENCE seq_orders RESTART WITH 100;\n\
         DROP DATABASE legacy_db;\n\
         CREATE OR REPLACE VIEW v_active AS SELECT arr[idx], '[x]', [Order Details] FROM dbo.orders;\n\
         ALTER TABLE dbo.items ADD col_a INT;\n\
         ALTER TABLE sales.items ADD col_b INT;\n\
         SELECT * FROM dbo.users;\n",
    )
    .unwrap();
    let sql_c = chunk_file(&sql_path, "test_repo");
    assert!(!sql_of_type(&sql_c, "ALTER SEQUENCE").is_empty());
    assert!(!sql_of_type(&sql_c, "DROP DATABASE").is_empty());
    let views = sql_of_type(&sql_c, "CREATE OR REPLACE VIEW");
    assert_eq!(views.len(), 1);
    assert!(views[0].code.contains("arr[idx]"));
    assert!(views[0].code.contains("'[x]'"));
    assert!(views[0].code.contains("[Order Details]"));
    assert_eq!(sql_of_type(&sql_c, "ALTER TABLE").len(), 2, "different schemas must not merge");
    let sel = &sql_of_type(&sql_c, "SELECT")[0];
    assert_eq!(sel.symbol(), None, "SELECT DML should not claim to define a symbol");

    // C#: constructor body, operator, indexer, event, top-level remainder, global using
    let cs_path = dir.path().join("Program.cs");
    std::fs::write(
        &cs_path,
        "global using System.Text;\n\
         Console.WriteLine(\"top-level\");\n\
         public class Box {\n\
             public Box(int v) { Value = v; }\n\
             public int Value { get; }\n\
             public int this[int i] => i;\n\
             public event Action Changed;\n\
             public static Box operator +(Box a, Box b) => new Box(a.Value + b.Value);\n\
         }\n",
    )
    .unwrap();
    let cs_c = chunk_file(&cs_path, "test_repo");
    let box_cls = cs_c
        .iter()
        .find(|c| c.r#type == "class_declaration" && c.symbol().as_deref() == Some("Box"))
        .expect("Box class");
    assert!(box_cls.code.contains("Value = v;"));
    assert!(box_cls.code.contains("operator +"));
    assert!(box_cls.code.contains("this[int i]"));
    assert!(box_cls.code.contains("event Action Changed"));
    assert!(cs_c.iter().any(|c| c.r#type == "file_remainder" && c.code.contains("top-level")));
    assert!(cs_c[0].dependencies.contains(&"System.Text".to_string()));

    // Java: package containing `package`, varargs, no class duplication in remainder
    let java_path = dir.path().join("VarArgs.java");
    std::fs::write(
        &java_path,
        "package my.package.app;\n\
         public class VarArgs {\n\
             public void log(String... args) {}\n\
         }\n",
    )
    .unwrap();
    let java_c = chunk_file(&java_path, "test_repo");
    let varargs_cls = java_c
        .iter()
        .find(|c| c.r#type == "class_declaration" && c.symbol().as_deref() == Some("VarArgs"))
        .expect("VarArgs class");
    let CodeChunkKind::Java(jf) = &varargs_cls.kind else { panic!() };
    assert_eq!(jf.namespace.as_deref(), Some("my.package.app"));
    assert!(varargs_cls.code.contains("String... args"));
    assert!(!java_c.iter().any(|c| c.r#type == "file_remainder" && c.code.contains("public class VarArgs")));

    // C++: `struct Foo make()`, `operator()`, template header, default/variadic params
    let cpp_path = dir.path().join("ops.hpp");
    std::fs::write(
        &cpp_path,
        "struct Foo { int x; };\n\
         struct Foo make(int a = 1) { return Foo{a}; }\n\
         template<typename T>\n\
         T id(T x) { return x; }\n\
         struct Functor {\n\
             int operator()(int v) const { return v; }\n\
         };\n",
    )
    .unwrap();
    let cpp_c = chunk_file(&cpp_path, "test_repo");
    let make_fn = cpp_c.iter().find(|c| c.symbol().as_deref() == Some("make")).expect("struct Foo make()");
    let CodeChunkKind::Cpp(mf) = &make_fn.kind else { panic!() };
    assert!(mf.parameters.iter().any(|p| p.name == "a"));
    let id_fn = cpp_c.iter().find(|c| c.symbol().as_deref() == Some("id")).expect("template id");
    assert!(id_fn.code.contains("template<typename T>"));
    assert!(cpp_c.iter().any(|c| c.symbol().as_deref() == Some("Functor") && c.code.contains("operator()")));

    // React: nested component/hook no duplicate, single-param arrow, destructured TSX props, class component props
    let tsx_path = dir.path().join("Card.tsx");
    std::fs::write(
        &tsx_path,
        "export const Card = ({ title }: CardProps) => {\n\
             function Inner() { return <span/>; }\n\
             return <div>{title}<Inner/></div>;\n\
         };\n\
         export const Simple = props => <div>{props.name}</div>;\n\
         export class Legacy extends React.Component<LegacyProps> {\n\
             render() { return <div/>; }\n\
         }\n",
    )
    .unwrap();
    let tsx_c = chunk_file(&tsx_path, "test_repo");
    let inner_count = tsx_c.iter().filter(|c| c.symbol().as_deref() == Some("Inner")).count();
    assert_eq!(inner_count, 1, "nested component must not be emitted twice");
    let card = tsx_c.iter().find(|c| c.symbol().as_deref() == Some("Card")).unwrap();
    let CodeChunkKind::React(cf) = &card.kind else { panic!() };
    assert!(cf.props.iter().any(|p| p.name == "title" && p.r#type == "CardProps"));
    let simple = tsx_c.iter().find(|c| c.symbol().as_deref() == Some("Simple")).unwrap();
    let CodeChunkKind::React(sf) = &simple.kind else { panic!() };
    assert!(sf.props.iter().any(|p| p.name == "props"));
    let legacy = tsx_c.iter().find(|c| c.symbol().as_deref() == Some("Legacy")).unwrap();
    let CodeChunkKind::React(lf) = &legacy.kind else { panic!() };
    assert!(lf.props.iter().any(|p| p.r#type == "LegacyProps"));

    // JS/TS: single-param arrow, comments in params, re-export deps, static block & index signature
    let ts_path = dir.path().join("mod.ts");
    std::fs::write(
        &ts_path,
        "export { x } from './reexp';\n\
         export const double = n => n * 2;\n\
         export function greet(/* doc */ name: string) { return name; }\n\
         export class Bag {\n\
             [key: string]: number;\n\
             static { console.log('init'); }\n\
         }\n",
    )
    .unwrap();
    let ts_c = chunk_file(&ts_path, "test_repo");
    assert!(ts_c[0].dependencies.contains(&"./reexp".to_string()));
    let dbl = ts_c.iter().find(|c| c.symbol().as_deref() == Some("double")).unwrap();
    let CodeChunkKind::TypeScript(df) = &dbl.kind else { panic!() };
    assert_eq!(df.parameters.len(), 1);
    assert_eq!(df.parameters[0].name, "n");
    let greet = ts_c.iter().find(|c| c.symbol().as_deref() == Some("greet")).unwrap();
    let CodeChunkKind::TypeScript(gf) = &greet.kind else { panic!() };
    assert_eq!(gf.parameters.len(), 1);
    assert_eq!(gf.parameters[0].name, "name");
    let bag = ts_c.iter().find(|c| c.r#type == "class_declaration").unwrap();
    assert!(bag.code.contains("[key: string]: number;"));
    assert!(bag.code.contains("static { console.log('init'); }"));

    // Python: class-level statement inside `if` preserved in class outline
    let py_path = dir.path().join("flags.py");
    std::fs::write(
        &py_path,
        "class Config:\n    if ENABLED:\n        MODE = 'fast'\n    def run(self):\n        return 1\n",
    )
    .unwrap();
    let py_c = chunk_file(&py_path, "test_repo");
    let cfg = py_c.iter().find(|c| c.r#type == "class_definition").unwrap();
    assert!(cfg.code.contains("if ENABLED:"));
    assert!(cfg.code.contains("MODE = 'fast'"));
}

#[test]
fn round2_regression_sql_cte_alter_order_c_declarator_cpp_operator_react_defaults() {
    let dir = tempfile::tempdir().unwrap();

    // SQL: CTE preserved, ALTER TABLE keeps relative position, GRANT ON TABLE skips TABLE keyword
    let sql_path = dir.path().join("r2.sql");
    std::fs::write(
        &sql_path,
        "CREATE TABLE dbo.orders (id INT);\n\
         ALTER TABLE dbo.orders ADD total INT;\n\
         WITH recent AS (SELECT id FROM dbo.orders) SELECT * FROM recent;\n\
         GRANT SELECT ON TABLE dbo.orders TO analyst;\n",
    )
    .unwrap();
    let sql_c = chunk_file(&sql_path, "test_repo");
    let cte = sql_c.iter().find(|c| c.code.contains("WITH recent")).expect("CTE chunk preserved");
    assert!(cte.code.contains("SELECT * FROM recent"));
    let alter_idx = sql_c
        .iter()
        .position(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.statement_type.as_deref() == Some("ALTER TABLE")))
        .expect("ALTER TABLE chunk");
    let cte_idx = sql_c.iter().position(|c| c.code.contains("WITH recent")).unwrap();
    assert!(alter_idx < cte_idx, "ALTER TABLE must keep its original file position");
    let grant = sql_c
        .iter()
        .find(|c| matches!(&c.kind, CodeChunkKind::Sql(f) if f.statement_type.as_deref() == Some("GRANT")))
        .expect("GRANT chunk");
    let CodeChunkKind::Sql(gf) = &grant.kind else { panic!() };
    assert_eq!(gf.object_name.as_deref(), Some("orders"));

    // C: array declarator name `buf` (not `SIZE`), `(void)` ignored
    let c_path = dir.path().join("r2.c");
    std::fs::write(
        &c_path,
        "int fill(char buf[SIZE]) { return 0; }\nint init(void) { return 1; }\n",
    )
    .unwrap();
    let c_chunks = chunk_file(&c_path, "test_repo");
    let fill = c_chunks.iter().find(|c| c.symbol().as_deref() == Some("fill")).unwrap();
    let CodeChunkKind::C(ff) = &fill.kind else { panic!() };
    assert_eq!(ff.parameters.len(), 1);
    assert_eq!(ff.parameters[0].name, "buf");
    let init = c_chunks.iter().find(|c| c.symbol().as_deref() == Some("init")).unwrap();
    let CodeChunkKind::C(inf) = &init.kind else { panic!() };
    assert!(inf.parameters.is_empty(), "(void) must not produce a parameter named void");

    // C++: `my_operator()` must not be mangled as `operator()`
    let cpp_path = dir.path().join("r2.cpp");
    std::fs::write(&cpp_path, "int my_operator(int x) { return x; }\n").unwrap();
    let cpp_chunks = chunk_file(&cpp_path, "test_repo");
    assert!(cpp_chunks.iter().any(|c| c.symbol().as_deref() == Some("my_operator")));

    // React: default-valued destructured props `{ title = "x" }` extracted
    let tsx_path = dir.path().join("Banner.tsx");
    std::fs::write(
        &tsx_path,
        "export const Banner = ({ title = 'Hi' }: Props) => <h1>{title}</h1>;\n",
    )
    .unwrap();
    let tsx_chunks = chunk_file(&tsx_path, "test_repo");
    let banner = tsx_chunks.iter().find(|c| c.symbol().as_deref() == Some("Banner")).unwrap();
    let CodeChunkKind::React(bf) = &banner.kind else { panic!() };
    assert!(bf.props.iter().any(|p| p.name == "title"));

    // DocumentChunk conversion omits duplicate `code` payload key and protects base keys
    let doc_chunks = mcp_nano_lib::services::ingestion::code_chunker::code_chunks_to_document_chunks(
        tsx_chunks,
        Some(mcp_nano_lib::services::ingestion::code_chunker::Language::TypeScriptTsx),
    );
    assert!(!doc_chunks[0].metadata.contains_key("code"));
    let meta = doc_chunks[0].chunk_metadata();
    assert!(meta.contains_key("content"));
    assert!(!meta.contains_key("code"));
}

#[test]
fn csharp_all_constructors_primary_ctor_and_namespace_without_boilerplate_remainder() {
    let mut src = String::from(
        "using System;\n\
         using System.Collections.Generic;\n\
         namespace MyApp.Domain.Orders;\n\
         public class OrderService(IDb db, ILogger logger) : BaseService(logger) {\n\
             private static readonly int DefaultLimit = 10;\n\
             private readonly IDb _db = db;\n\
             static OrderService() { DefaultLimit.ToString(); }\n\
             public OrderService(IDb db) : this(db, NullLogger.Instance) { }\n\
             public OrderService(string conn) : base(null) => _db = new Db(conn);\n\
             private OrderService(OrderService other) { _db = other._db; }\n\
             public int Count => _db.Count;\n\
             public class NestedDto { public string Id { get; set; } }\n\
             public static implicit operator string(OrderService s) => s._db.ToString();\n",
    );
    for i in 0..25 {
        src.push_str(&format!(
            "    public string ProcessOrder{i}(int id, string code) {{\n\
                 var item = _db.Find(id);\n\
                 if (item == null) throw new InvalidOperationException(code);\n\
                 return item.ToString() + code + \"{i}\";\n\
             }}\n"
        ));
    }
    src.push_str("}\n");
    let chunks = chunk_src("OrderService.cs", &src);
    assert!(
        chunks.iter().all(|c| c.r#type != "file_remainder"),
        "using/namespace-only remainder must be dropped"
    );
    let cls = chunks
        .iter()
        .find(|c| c.r#type == "class_declaration" && c.symbol().as_deref() == Some("OrderService"))
        .expect("OrderService class");
    let CodeChunkKind::CSharp(f) = &cls.kind else {
        panic!("expected CSharp chunk");
    };
    assert_eq!(f.namespace.as_deref(), Some("MyApp.Domain.Orders"));
    assert_eq!(f.parameters.len(), 2);
    assert!(cls.code.starts_with("namespace MyApp.Domain.Orders;"));
    assert!(cls.code.contains("OrderService(IDb db, ILogger logger)"));
    assert!(cls.code.contains("static OrderService()"));
    assert!(cls.code.contains(": this(db, NullLogger.Instance)"));
    assert!(cls.code.contains("=> _db = new Db(conn);"));
    assert!(cls.code.contains("private OrderService(OrderService other)"));
    assert!(cls.code.contains("NestedDto"));
    assert!(cls.code.contains("implicit operator string"));
    assert!(chunks.iter().any(|c| c.symbol().as_deref() == Some("ProcessOrder0")));
}

#[test]
fn oversized_interfaces_stay_single_unsplit_chunk_across_languages() {
    let splitter = code_splitter();

    let mut cs_iface = String::from("using System;\nnamespace Big;\npublic interface IHuge {\n");
    let mut java_iface = String::from("package big;\npublic interface Huge {\n");
    let mut ts_iface = String::from("export interface HugeTs {\n");
    let mut rs_trait = String::from("pub trait HugeTrait {\n");
    let mut py_proto = String::from("from typing import Protocol\nclass HugeProto(Protocol):\n");
    let mut cpp_iface = String::from("namespace big {\nclass IHugeCpp {\npublic:\n    virtual ~IHugeCpp() = default;\n");

    for i in 0..160 {
        cs_iface.push_str(&format!(
            "    Task<string> ExecuteOperationWithLongName_{i}(string tenantId, string userId);\n"
        ));
        java_iface.push_str(&format!(
            "    String executeOperationWithLongName_{i}(String tenantId, String userId);\n"
        ));
        ts_iface.push_str(&format!(
            "    executeOperationWithLongName_{i}(tenantId: string, userId: string): Promise<string>;\n"
        ));
        rs_trait.push_str(&format!(
            "    fn execute_operation_with_long_name_{i}(&self, tenant_id: &str) -> String {{ tenant_id.to_string() }}\n"
        ));
        py_proto.push_str(&format!(
            "    def execute_operation_with_long_name_{i}(self, tenant_id: str, user_id: str) -> str: ...\n"
        ));
        cpp_iface.push_str(&format!(
            "    virtual void executeOperationWithLongName_{i}(const char* tenantId) = 0;\n"
        ));
    }
    cs_iface.push_str("}\n");
    java_iface.push_str("}\n");
    ts_iface.push_str("}\n");
    rs_trait.push_str("}\n");
    cpp_iface.push_str("};\n}\n");

    let cases = [
        ("IHuge.cs", cs_iface, code_chunker::Language::CSharp),
        ("Huge.java", java_iface, code_chunker::Language::Java),
        ("huge.ts", ts_iface, code_chunker::Language::TypeScript),
        ("huge.rs", rs_trait, code_chunker::Language::Rust),
        ("huge.py", py_proto, code_chunker::Language::Python),
        ("huge.hpp", cpp_iface, code_chunker::Language::Cpp),
    ];

    for (name, src, lang) in cases {
        assert!(src.len() > 6_000, "{name} fixture must exceed 6000 chars");
        let docs = code_chunker::chunk_source_to_documents(
            Path::new(name),
            &src,
            Some(lang),
            "repo",
            Some(name),
            &splitter,
            384,
        );
        assert_eq!(docs.len(), 1, "{name} should stay in 1 chunk, got {}", docs.len());
        assert_eq!(docs[0].metadata.get("keep_whole").and_then(|v| v.as_bool()), Some(true), "{name}");
        assert!(docs[0].content.contains("executeOperationWithLongName_159") || docs[0].content.contains("execute_operation_with_long_name_159") || docs[0].content.contains("ExecuteOperationWithLongName_159"), "{name}");
    }
}

#[test]
fn large_classes_keep_full_constructors_and_nested_types_across_oop_languages() {
    let mut cpp_src = String::from(
        "#include <string>\nnamespace core {\nclass Engine {\npublic:\n    int rate;\n    explicit Engine(int r) : rate(r) { if (rate < 0) rate = 0; }\n    struct Inner { int x; };\n    friend class Tester;\n    void nonInline();\n",
    );
    for i in 0..25 {
        cpp_src.push_str(&format!(
            "    int compute_{i}(int input) {{\n        int total = input + rate + {i};\n        total *= 2;\n        return total;\n    }}\n"
        ));
    }
    cpp_src.push_str("};\n}\n");
    let cpp_chunks = chunk_src("engine.hpp", &cpp_src);
    assert!(cpp_chunks.iter().all(|c| c.r#type != "file_remainder"));
    let eng = cpp_chunks
        .iter()
        .find(|c| c.r#type == "class_specifier" && c.symbol().as_deref() == Some("Engine"))
        .expect("Engine class");
    assert!(eng.code.contains("namespace core;"));
    assert!(eng.code.contains("explicit Engine(int r) : rate(r)"));
    assert!(eng.code.contains("struct Inner"));
    assert!(eng.code.contains("friend class Tester;"));
    assert!(eng.code.contains("compute_0"));

    let tsx_src = "import React from 'react';\nexport interface CardProps { title: string; count: number; }\nexport const Card = ({ title }: CardProps) => <div>{title}</div>;\n";
    let tsx_chunks = chunk_src("Card.tsx", tsx_src);
    assert!(tsx_chunks.iter().all(|c| c.r#type != "file_remainder"));
    let iface = tsx_chunks
        .iter()
        .find(|c| c.r#type == "interface_declaration" && c.symbol().as_deref() == Some("CardProps"))
        .expect("CardProps interface in tsx");
    assert!(iface.keep_whole);
}

#[test]
fn small_verbatim_class_is_not_split_by_token_splitter() {
    let splitter = code_splitter();
    let src = "public class SmallService {\n    private readonly IDb _db;\n    public SmallService(IDb db) { _db = db; }\n    public string Run() { return _db.Get(); }\n}\n";
    let docs = code_chunker::chunk_source_to_documents(
        Path::new("SmallService.cs"),
        src,
        Some(code_chunker::Language::CSharp),
        "repo",
        Some("SmallService.cs"),
        &splitter,
        384,
    );
    assert_eq!(docs.len(), 1);
    assert!(docs[0].content.contains("return _db.Get();"));
}
