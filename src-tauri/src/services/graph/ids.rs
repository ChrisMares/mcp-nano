use sha2::{Digest, Sha256};

use super::types::NodeKind;

pub fn file_node_id(repo_name: &str, file_path: &str) -> String {
    format!("file:{repo_name}:{file_path}")
}

pub fn node_id(
    repo_name: &str,
    file_path: &str,
    kind: NodeKind,
    name: &str,
    line: i64,
) -> String {
    let kind_str = kind.as_str();
    let mut hasher = Sha256::new();
    hasher.update(repo_name.as_bytes());
    hasher.update(b":");
    hasher.update(file_path.as_bytes());
    hasher.update(b":");
    hasher.update(kind_str.as_bytes());
    hasher.update(b":");
    hasher.update(name.as_bytes());
    hasher.update(b":");
    hasher.update(line.to_string().as_bytes());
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
}
