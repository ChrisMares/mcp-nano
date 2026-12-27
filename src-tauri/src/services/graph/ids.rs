use sha2::{Digest, Sha256};

use super::types::NodeKind;

fn escape_component(value: &str) -> String {
    value.replace('%', "%25").replace(':', "%3A")
}

pub fn file_node_id(repo_name: &str, file_path: &str) -> String {
    if repo_name.contains(':') || file_path.contains(':') {
        format!(
            "file:{}:{}",
            escape_component(repo_name),
            escape_component(file_path)
        )
    } else {
        format!("file:{repo_name}:{file_path}")
    }
}

fn hash_component(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

pub fn node_id(
    repo_name: &str,
    file_path: &str,
    kind: NodeKind,
    name: &str,
    line: i64,
) -> String {
    let kind_str = kind.as_str();
    let line_str = line.to_string();
    let mut hasher = Sha256::new();
    if [repo_name, file_path, kind_str, name, line_str.as_str()]
        .iter()
        .any(|part| part.contains(':'))
    {
        for part in [repo_name, file_path, kind_str, name, line_str.as_str()] {
            hash_component(&mut hasher, part);
        }
    } else {
        hasher.update(repo_name.as_bytes());
        hasher.update(b":");
        hasher.update(file_path.as_bytes());
        hasher.update(b":");
        hasher.update(kind_str.as_bytes());
        hasher.update(b":");
        hasher.update(name.as_bytes());
        hasher.update(b":");
        hasher.update(line_str.as_bytes());
    }
    let digest = hasher.finalize();

    let mut out = String::with_capacity(kind_str.len() + 1 + 32);
    out.push_str(kind_str);
    out.push(':');
    for b in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_node_id_is_repo_scoped() {
        assert_eq!(
            file_node_id("my-repo", "src/main.rs"),
            "file:my-repo:src/main.rs"
        );
        assert_ne!(
            file_node_id("repo-a", "src/main.rs"),
            file_node_id("repo-b", "src/main.rs")
        );
    }

    #[test]
    fn node_id_is_deterministic_and_scoped() {
        let a = node_id("repo-a", "src/a.ts", NodeKind::Function, "foo", 3);
        let b = node_id("repo-a", "src/a.ts", NodeKind::Function, "foo", 3);
        let c = node_id("repo-b", "src/a.ts", NodeKind::Function, "foo", 3);
        let d = node_id("repo-a", "src/a.ts", NodeKind::Function, "foo", 4);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert!(a.starts_with("function:"));
        assert_eq!(a.len(), "function:".len() + 32);
    }

    #[test]
    fn delimiter_components_do_not_collide() {
        assert_ne!(
            file_node_id("a:b", "src/c.rs"),
            file_node_id("a", "b:src/c.rs")
        );
        assert_eq!(
            file_node_id("plain", "src/c.rs"),
            "file:plain:src/c.rs"
        );
        let one = node_id("a:b", "src/c.rs", NodeKind::Function, "f", 1);
        let two = node_id("a", "b:src/c.rs", NodeKind::Function, "f", 1);
        assert_ne!(one, two);
        let colon_name = node_id("repo", "src/c.rs", NodeKind::Function, "ns::f", 1);
        let other = node_id("repo", "src/c.rs", NodeKind::Function, "ns:", 1);
        assert_ne!(colon_name, other);
    }
}
