# Full code review: graph logic, chunking, embedding

Read-only review; no source files were changed. This covers the graph pipeline (extraction per language, resolution, storage, traversal, viewer data), all code chunkers per language, and the embedding/RAG stack. Findings are ordered by severity within each section.

---

## 1. Highest-impact logical errors (fix first)

1. **Graph resolution invents cross-file edges for qualified names.** `resolve_one` falls through to `resolve_by_name`, which ends in an unconditional bare-tail lookup (`resolve/mod.rs:703`, `name_match.rs:190-191`). In a Rust repo with `impl Foo { fn new() {} }`, `Vec::new()` resolves to `Foo::new`; C++ `std::move()` / `std::sort()` and unresolved `self.foo()` do the same. Do not fall back to tail-name matching for qualified names whose receiver didn't resolve locally/imported.
2. **Incremental indexing never retries failed call/JSX refs that depend on an import alias or default export.** `resolve_file_incremental` only retries `name_tail IN (new_symbol_names)` plus failed import refs (`resolve/mod.rs:508-536`, `store.rs:788-853`). Indexing `Component()` before `Component.tsx` (whose default export is named `InternalName`) leaves the call failed forever. Retry failed refs whose source files import the new file, or include imported local names/default aliases in the retry set.
3. **Point IDs for code chunks are silently randomized.** Chunk IDs are readable strings like `main.rs-foo-1a2b3c4d` (`helpers.rs:247-255`), which fail `Uuid::parse_str`, so `embed_and_upsert_documents` generates a fresh random UUID for essentially every named code chunk (`ingestion_service.rs:1196-1199`). The original ID is neither stored nor logged. Use stable UUIDv5 or store the chunk ID in payload.
4. **SQL chunking drops `WITH`/CTE and `MERGE` statements and reorders `ALTER TABLE` chunks.** Only `statement.named_child(0)` is inspected (`sql.rs:295`); in tree-sitter-sequel a CTE statement starts with `keyword_with`, so the outer SELECT is lost and the CTE subquery is chunked alone. `STATEMENT_NODE_TYPES` also lists grammar kinds that don't exist (`merge`, `grant`, `transaction`, etc., `sql.rs:20-65`). `merge_alter_table_chunks` appends all merged ALTER chunks after every non-ALTER chunk, reordering the file (`sql.rs:804-853`).
5. **Graph edges returned to the viewer are lossy and filtered in Rust.** `find_edges_in_repo_between` selects only `source,target,kind`, scans every edge in the repo, filters in Rust, and returns edges with `metadata/line/column/provenance = None` (`store.rs:1283-1323`). Parallel call edges collapse (line/column identity becomes `-1`), and JSX metadata is lost. Filter `source/target IN (...)` in SQL and use `row_to_edge`.
6. **Failed import aliases/defaults + external wildcard false positives in resolution.** `resolve_fqn_import` returns any candidate at `len == 1` (and makes its own `candidates.len() == 1` check unreachable) (`imports.rs:288-304`). Re-exported/default-imported owner members fail to resolve (`imports.rs:540-564`). `find_exported_in_file_inner`'s non-exported fallback can match non-exported class methods (`imports.rs:707-721`). Import resolution order lets repo-root `math.h` win over relative includes (`imports.rs:36-38`), and `normalize_rel_path` silently discards excess `..` (`imports.rs:464-476`).
7. **Builtin-name suppression drops real user calls in Python and Rust.** `PYTHON_BUILTINS` contains common method/function names (`get`, `update`, `items`, `append`, `format`, `split`, …) and is applied to the tail of every call (`python.rs:37-59,124-125`). Rust's `RUST_COMMON_CALLS` similarly drops `obj.get()`, `obj.insert()`, local `fn get()` (`rust_lang.rs:356-357`). Attribute/member calls should not be filtered by bare method tail.
8. **Payload metadata can be overwritten by user metadata, and code text is stored twice.** `DocumentChunk::chunk_metadata` merges `self.metadata` after the base fields (`types.rs:661-674`), so website metadata (copied directly from request metadata, `website.rs:1942`) can replace `content`, `chunk_index`, etc. `embed_and_upsert_documents` re-applies only a subset of authoritative keys, not `content`/`chunk_index`. Code chunks carry both `code` (`types.rs:276`) and `content` (`types.rs:666`), contradicting the Qdrant comment and doubling payload size.
9. **Unordered Qdrant scroll returns arbitrary chunks.** `scroll_items` has no `order_by` (`qdrant_service.rs:340-346`); `fetch_chunks_by_node_ids` fetches a per-node limit then sorts that subset (`rag/mod.rs:84-116`), and `fetch_node_code` similarly takes up to 6 arbitrary chunks (`graph_viewer/data.rs:699-734`). Large nodes can lose leading chunks.
10. **Non-atomic graph replacement can destroy the previous graph.** `replace_repo_resolved` deletes the repo in one transaction then inserts in many separate transactions (`store.rs:118-224`); cancellation or a mid-way DB error leaves a truncated graph. `resolve_file_incremental` spans several transactions too (`resolve/mod.rs:473-541`).

---

## 2. Graph logic

### Extraction (per language)

**Shared (`graph/extract/mod.rs`)**
- `add_ref` dedup key `(from_node_id, name, kind, line)` ignores `column` and `candidates` (`mod.rs:354-356`). Same-line calls collapse; a call and JSX render of the same name on one line drop the JSX marker so resolution takes the non-JSX path.
- Unreachable `Language::Sql` arm after early return (`mod.rs:54,81`).
- `add_node` hardcodes `docstring: None`, `visibility: None`, `is_abstract: false`, empty `type_parameters` (`mod.rs:233-242`); schema fields are never populated.

**C/C++ (`c_cpp.rs`)**
- Namespace-qualified free functions (`void ns::helper()`) are classified `Method` because any `qualified_identifier` sets `has_explicit_qual` (`c_cpp.rs:119-125,204-213`); out-of-line methods attach `Contains` to the file/namespace, not the class (`c_cpp.rs:127-131`).
- Class base clauses and function header/initializer expressions are skipped (`c_cpp.rs:113,140`), so `struct D : Base` gives no `Extends` and constructor initializer calls are missed.
- Valid declarators (`parenthesized_declarator`, `attributed_declarator`, `operator_cast`) return `None` (`c_cpp.rs:187-215`).
- Local classes inherit a stale enclosing type prefix (`c_cpp.rs:117-140,169-174`).

**Java/C# (`java_cs.rs`)**
- Nested types lose outer levels: `next_enclosing` stores `name`, not `qname` (`java_cs.rs:204-207,236-237`), so `Outer.Inner.m` becomes `Inner.m`.
- Generic bounds, Java `throws`, and C# method `where` constraints are never traversed (`java_cs.rs:221-238,320-333`).
- `extract_type_refs_under` silently stops on unknown node kinds (`java_cs.rs:503-588`, `_ => {}`), missing e.g. C# `function_pointer_type`, Java record patterns.
- Text-based C# `using global::Foo.Bar` retains the `global::` prefix (`java_cs.rs:154-185`).

**Python (`python.rs`)**
- Builtin-tail suppression bug above (`python.rs:37-59,124-125`).
- Nested functions get `qualified_name == name` because only enclosing classes are tracked (`python.rs:263-265,293-294`).
- `async` detection is textual and misses `async<TAB>def` (`python.rs:267`).

**Rust (`rust_lang.rs`)**
- `impl` resolution depends on declaration order/bare names; `impl Foo` before `struct Foo` falls back to file scope; `impl crate::a::Foo` doesn't match key `"Foo"`; duplicate bare names overwrite (`rust_lang.rs:143,201,223,247,285-288`).
- `strip_rust_generics` drops `>` at depth 0, turning `->` into `-` and closing nested generics early (`rust_lang.rs:536-542`).
- Impl/trait/type-alias `where` clauses and type parameters aren't walked for refs (`rust_lang.rs:244-305`); `scoped_type_identifier` stops recursion (`rust_lang.rs:586-599`).
- `RUST_COMMON_CALLS` suppresses arbitrary user method calls (`rust_lang.rs:356-357`).
- Supertraits emitted as `References` rather than inheritance (`rust_lang.rs:244-246`).

**TS/JS/React (`ts_js_react.rs`)**
- Local export aliases ignored: `export { foo as default }` doesn't register a default export; `export { foo as bar }` loses `bar` (`ts_js_react.rs:692-701`).
- Call-expression heritage is dropped: `class C extends mixin(Base)` produces no `Extends` and skips `Base` reference (`ts_js_react.rs:1143,1195`); only first `extends_clause.value` is considered.
- Interface generic extends args not extracted (`ts_js_react.rs:1202-1219`); type-parameter constraints skipped for classes/functions/methods/interfaces/aliases.
- Class fields with arrow functions aren't methods and their bodies are mis-scoped (`ts_js_react.rs:439-442`); `class` expressions (including `export default class {}`) produce no node.
- `extract_value_symbol_refs_depth` misses arrays, object shorthand, spreads, etc. (`ts_js_react.rs:949-973`).
- Dead `import_alias` arm (`ts_js_react.rs:977-1009`); redundant `(is_jsx || has_jsx) && ... && has_jsx` (`:366,459`).

### Resolution (`resolve/`)

- Tail-fallback false positives and arbitrary tie-breaking in `pick_best` (`name_match.rs:221-261`): first candidate wins on ties and candidate order is insertion-order dependent.
- Snapshot resurrection loses `candidates`, hence JSX marker/metadata, when edges are turned back into refs (`resolve/mod.rs:456-469`, `store.rs:346-359`).
- External unresolved imports are stored as failed refs and reloaded repo-wide on every incremental update (`resolve/mod.rs:251-258,532`); wildcard external imports are not recorded as external at all (`resolve/mod.rs:251-258,690-700`).
- Re-export traversal is capped at depth 2 with dead visited-set budget checks (`depth > 2` and `MAX_IMPORT_VISITED_FILES`, `imports.rs:617-634,726,761`).
- `resolve_js_ts_import` has unused `language` parameter (`imports.rs:52-55,106`).
- `find_edges_in_repo_between`/`get_existing_file_import_pairs` re-queried multiple times in one incremental update (`resolve/mod.rs:489,504,538,556`).

### Storage / traversal / IDs

- `find_edges_in_repo_between` lossy/full scan (above).
- `list_repos` hardcodes `unresolved_pending/failed = 0` and omits repos with only `graph_files` rows (`store.rs:1091-1097`).
- `group_adjacency`/`get_edges_for_nodes` duplicate intra-set edges for `Both` and only attach edges to `source` buckets (`store.rs:613-653`, `traverse.rs:770-776`).
- `get_children` returns members in arbitrary hash-ID order rather than source line order (`traverse.rs:709-726`); MCP `members` output is affected.
- `get_impact_radius` re-queries `get_nodes_by_ids` every wave for nodes already in memory, and fetches `Contains` edges only to filter them in Rust (`traverse.rs:480,545-547`); `NodeKind::File` isn't treated as a container for expansion.
- `find_path` clones entire `Vec<PathStep>` per edge per level (`traverse.rs:659-678`); use a predecessor map.
- `load_direct_connections` doesn't mark disallowed-kind nodes visited, so they can be revisited (`store.rs:1385-1391`).
- Node IDs concatenate fields without escaping (`ids.rs:5-7,17-26`); `repo:"a:b", path:"c"` and `repo:"a", path:"b:c"` collide, and IDs are global primes across repos. Length-prefix/hash structured fields.
- `GraphService::replace_repo_extraction`, `resolve_repo`, `get_call_graph`, `find_usages`, `get_ancestors` have no production callers. Store queries with no callers: `pool`, `get_nodes_by_file`, `get_nodes_by_kind`, `get_nodes_by_lower_name`, `get_imports_by_file`, `get_cross_file_incoming_edges_with_target` (needless transaction), `upsert_file`, `insert_imports`; several more are tests-only.
- Schema dead surface: extractors never produce `NodeKind::{Protocol,Property,Field,Variable,Constant,EnumMember,Parameter,Import,Export,Route}` nor `EdgeKind::{Exports,TypeOf,Returns}`; `EdgeProvenance::Scip` is never created.

### Graph viewer / MCP integration

- `match_chunk_node` returns the file node as fallback even for an unmatched symbol chunk (`graph/mod.rs:449`), then `ingest_file` stamps the file node's ID and line range onto that chunk (`ingestion_service.rs:929-954`). This masks chunker/extractor mismatches and mislabels code chunks.
- `fetch_node_code` unordered scroll subset (above); `load_neighborhood` adds file children even in Callers/Callees mode when traversal returns only the root (`data.rs:667-675`).
- `execute_traverse` picks `include_code` nodes from `HashMap` iteration order for impact/type hierarchy (`graph_tools.rs:264-268,337-341`) → nondeterministic; root is omitted from `include_code` for callers/callees unless the related list is empty (`:211,224,350-354`).
- `controllers/graph.rs:61-71`: when an existing viewer is alive but `send()` fails, `*guard = None` drops the `Child` without `terminate()`, orphaning the process.

---

## 3. Chunking (per language)

### Shared (`code_chunker/mod.rs`, `helpers.rs`, `calls.rs`, `oversized.rs`)
- Repeated file reads: `.h` detection reads source, `chunk_with_language` reads again, `chunk_file_to_documents` calls `language_for_file` again after splitting (`mod.rs:200,228,414`); also `ingest_file` re-reads for graph extraction (`ingestion_service.rs:913`).
- `chunk_generic_file` ignores `max_chunk_tokens` (`mod.rs:272-276`).
- SQL trait dispatch is bypassed in production (`mod.rs:107` vs early return at `:248-255`).
- `header_is_cpp` misses `using Alias =`, `enum class`, structs with inline methods (`mod.rs:156-179`).
- Chunk IDs built before `file_name_override` and `.C` lowercases to C (`mod.rs:200-223`); `MAX_CODE_CHUNK_CHARS` splitter doc mismatch and no max-token parameter (`oversized.rs:5-8,24-27`).
- `assemble_class_outline`: `always_lines` bypass the `MAX_CLASS_OUTLINE_CHARS` cap, first member always emitted, `omitted` counts blank entries (`helpers.rs:592-657`).
- Dead branches: `get_declarator_removal_span` `variable_declaration`/`lexical_declaration` case (`helpers.rs:537-543`), `build_remainder_code` overlapping-span branch (`helpers.rs:455-458`); `strip_sql_boilerplate` is tests-only (`helpers.rs:157`).
- `calls.rs`: misses C++ `new Foo()` (`new_expression` has no `constructor` field in C++) and Java `generic_type`/C# `generic_name` constructors because `last_name` only looks at fields (`calls.rs:292-294,346-359`); dead `"std::move"` entry (`:199`).

### SQL (`sql.rs`)
- `WITH`/CTE, `MERGE` dropped; nonexistent `STATEMENT_NODE_TYPES` entries (`sql.rs:20-65,295`).
- `ALTER TABLE` chunks reordered to end (`sql.rs:804-853`).
- Dead `_deps` plumbing through `merge_alter_table_chunks`/`inferred_chunk`/`regex_split_sql_text` (`sql.rs:570-575,638-641,656-660,804-807`).
- `GRANT ... ON TABLE foo` captures `TABLE` as object name (`sql.rs:1058-1059`); `sql_object_re` requires line-start so two same-line DDL statements aren't split (`sql.rs:76-84`).

### C (`c.rs`)
- `extract_declarator_name` lets later identifiers overwrite the real name: `char buf[SIZE]` yields parameter name `"SIZE"` (`c.rs:54-71,138`).
- `(void)` parameter becomes a parameter named `"void"` (`c.rs:147-155`).
- Dead `declaration_specifiers` branch (`c.rs:214-216`); `auto foo() -> Bar` ignores trailing return type (`c.rs:206-235`).

### C++ (`cpp.rs`)
- `full.find("operator()")` substring match corrupts ordinary names: `my_operator()` includes `()` in the function name (`cpp.rs:202-217`).
- `find_enclosing_class_name` omits the class-macro misparse check (`cpp.rs:258-263`).
- Destructor/operator/indexer outline gaps via shared helpers; always-lines cap bug.

### C# (`csharp.rs`)
- Class outline omits destructor/operator/indexer/event signatures (`csharp.rs:311-338`); `has_csharp_methods` misses operator/indexer bodies (`:280-286`).
- `normalize_csharp_using` strips `static`/`unsafe` only once and in fixed order, leaving `using static unsafe Foo` wrong (`csharp.rs:51-56`).

### Java (`java.rs`)
- `extract_package` checks a nonexistent `name` field (`java.rs:41-43`); text fallback handles normal packages.
- Interface/enum/record chunks emit full text while their methods are also emitted as separate chunks → duplicated bodies (`java.rs:170-189`).

### JavaScript (`js.rs`)
- Dead node kinds `"async_function"` / `"async_function_declaration"` in `node_is_async` (`js.rs:130-133`).
- `find_enclosing_class_name` returns `None` immediately on an unnamed nearest class instead of continuing (`js.rs:142-153`).
- Duplicates TS parameter extraction (`js.rs:93-128` vs `ts.rs:22-71`).

### TypeScript (`ts.rs`)
- `get_return_type` fallback scanning after `parameters_node.end_byte()` is unreachable for all chunked TS node kinds (`ts.rs:73-93`); removing it also simplifies `Dialect::return_type`.

### React/TSX (`react.rs`)
- Missing `object_assignment_pattern`: default-valued destructured props (`{ title = "x" }`) are dropped (`react.rs:131`).
- Class-component generic extraction scans direct children for `type_identifier`, but `type_parameters` children are `type_parameter` nodes → dead (`react.rs:424-432`).
- `JSX_TYPES` includes nonexistent `jsx_fragment` (`react.rs:11`); class components ignore `abstract_class_declaration` (`:488`); hook/component early returns skip inner functions (`:475-485`).

### Rust (`rust_lang.rs`)
- Dead field lookups in parameter extraction (`"name"`, `"type_annotation"`) and dead `"type"` fallback in `get_return_type` (`rust_lang.rs:62-67,84-88`).

### Python (`python.rs`)
- Potential panic: `code[..body_start]` where `code` comes from lossy UTF-8 decode but `body_start` is a source byte offset (`python.rs:317-323`); use `byte_slice_text` like other languages.
- Remainder chunks carry `PythonFields::default()`, producing `"Unknown"` in chunk IDs (`python.rs:69-75,481-486`).

### Website chunking (`website.rs`, found while reading)
- `simple_chunk` ignores `_chunk_overlap` entirely (`website.rs:2124-2158`) despite its doc; uses byte length for a char-based budget, and doesn't walk back for whitespace on the final chunk. Only the fallback when no splitter is supplied, but the API is misleading.

### Chunker types / metadata
- `ReactFields.is_exported` is never serialized or embedded (`types.rs:458-466,569-579`).
- `normalize_code("")` returns `"\n"` (`types.rs:738-740`) — verify this matches the reference for empty chunks.

### Cross-language duplication to consolidate
- Parameter extraction repeated in 8 languages; class outline builder repeated in 5; enclosing-type lookups repeated in 5; two separate SQL lexers (`helpers.rs:26-151` vs `sql.rs:736-796`) with divergent escape handling; dependency normalization repeated across rust/java/csharp/c/js; custom tree walks where `walk_preorder` exists.

---

## 4. Embedding & RAG

### Ingestion/Qdrant
- Random UUID replacement for non-UUID chunk IDs (`ingestion_service.rs:1196-1199`).
- **Stale metadata on hard splits:** `enforce_max_chunk_chars` clones metadata containing `"code"` with the original full text when it splits a code chunk (`ingestion_service.rs:1502-1525`, `types.rs:276`). It's also redundant now (both code and document paths already hard-split at 6000 chars) — remove or update metadata.
- Payload metadata override and duplicate code/content storage (`types.rs:661-674`, `website.rs:1942`); also `is_reserved_payload_key` doesn't protect `symbol`, `qualified_symbol`, `calls`, `members`, `type` from document metadata (`ingestion_service.rs:1421-1439`).
- Graph indexing failures are only logged while ingestion reports success (`ingestion_service.rs:556-570,704-723`).
- `texts` and `documents` duplicate full chunk content in memory (`ingestion_service.rs:1105-1106`); `upsert_items` only needs `&[&str]`.
- `ensure_collection` always returns `Ok(true)` with ignored bool (`qdrant_service.rs:117-135`); `Include` flags are effectively unused because payload is always fetched and flags only skip output population (`:299,317-325`); `scroll_items` unordered (`:340-346`).

### RAG
- `fetch_chunks_by_node_ids` arbitrary subset from unordered scroll; `.max(3)` overfetch and earlier-node budget bias (`rag/mod.rs:84-116`).
- `last_show_documents` is one global flag overwritten per request; mixed `show_documents` batches behave incorrectly (`rag/mod.rs:144,163,213-217`).
- Mixed batch of unranked empty-query symbol lookup and ranked text query sorts symbol results by zero score and can truncate them (`rag/mod.rs:171-200,370-399`).
- Dense cache clones the vector on every hit (`rag/mod.rs:245-259`); symbol definitions re-encode the same query for exact + fallback lookups (`symbols.rs:208-269`); `sort_by_key(chunk_location)` allocates per comparison (`symbols.rs:235,531-542`).
- `is_forward_declaration` checks `!code.contains(['{','}',';'])` but the doc/test use `"class Session"` without the semicolon; a real `class Session;` chunk would not be filtered (`symbols.rs:613-619`).

### Dense embedder
- `build_bert_input_tensors` clones the full attention mask only to return it as a fourth value that both dense and reranker discard (`dense.rs:176,204,304-306`; `reranker.rs:150`). Return a 3-tuple.
- Struct docs say mean-pool mask-aware, implementation uses CLS pooling + L2 norm (`dense.rs:35-39,204-221`); `traits.rs:37-39` claims arctic-embed uses `"query: "` while dense uses the full instruction.
- `encode_query` does `vecs.remove(0)` after `encode_documents`; panics if backend returns zero vectors (`dense.rs:240-247`). Validate output count in `encode_documents` like ingestion does.
- `config.json` parsed twice / duplicate `dim` in `DenseEmbedder` and `DenseModel` (`dense.rs:104-105,119-121,144`).

### Reranker
- `seq_len == 0` branch is unreachable with special tokens (`reranker.rs:139-148`); unused fourth mask output.

### GPU worker / CUDA memory / state
- Child process leaked if reader-thread spawn fails (`gpu_worker.rs:172-200`): `Child` is spawned first, thread spawn uses `?`; no kill on error.
- `receive_timeout` on `Disconnected` calls `child.wait()` with no timeout — can hang if stdout EOFs while child lives (`gpu_worker.rs:208-227`).
- CPU fallback only enabled when `on_change` is `Some`; `load_with_device(GPU)`/Reranker public loaders never enable it, and `embedder_state.rs:78` installs a no-op callback solely to satisfy this hidden prerequisite (`gpu_worker.rs:118-125`). `notify()` is called while holding the worker mutex (`:115-145`).
- `CudaMemory::check_batch` hardcodes 12 heads / 384 hidden (`cuda_memory.rs:49-53`) even though hidden size is read from config; `free_bytes` reloads 5 driver symbols and retains/releases the primary context on every batch (`:63-99`).

### BM25 / traits
- No parity bug found. Minor: `with_avg_len`/`without_stemmer` are test-only (`bm25.rs:79-89`); apostrophe stopwords can never be emitted by `tokenize_simple` (`:33-49`); redundant token clones (`:108`); `SparseVector::new` is test-only and `to_tuples` silently truncates mismatched arrays (`traits.rs`).

---

## 5. Suggested fix order

1. Resolution correctness: remove/blunt bare-tail fallback for qualified names; fix import alias/default retry; fix `resolve_fqn_import` len==1; fix `find_exported_in_file_inner` non-exported fallback; preserve JSX markers in snapshots; add external-wildcard guard.
2. Graph store correctness: make `find_edges_in_repo_between` SQL-filtered and lossless; make repo/file replacement atomic; fix `list_repos` stats; deterministic `pick_best`/`get_children`.
3. Extraction bugs: Python/Rust builtin filtering; Python/Java nested qnames; Rust `strip_rust_generics` + impl ordering; C++ qualified functions/bases; TS export aliases/heritage/type params; `add_ref` dedup key.
4. Chunking bugs: SQL CTE/MERGE and ALTER ordering; C declarator name; React props/class generics; C++ `operator`; website `simple_chunk` overlap; Python byte slicing.
5. Embedding/payload correctness: stable point IDs; metadata protection + single canonical text key; deterministic ordered scroll; remove dead attention-mask clone; fix worker cleanup/blocking and CUDA dimensions.
6. Dead code/simplification cleanup: consolidate per-language parameter/outline/walker helpers, remove unused store/traversal APIs and unused schema fields or populate them, drop redundant `enforce_max_chunk_chars`/duplicate reads/clones.
