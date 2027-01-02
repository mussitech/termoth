//! The names of files and folders that usually hold secrets. Nothing reads or writes one without
//! the person's or another agent's say.
//!
//! shortcut: names only, grow the list when one is missing.

/// Extensions of source code about secrets. A file with any other, or none, holds data.
const SOURCE: [&str; 20] = [
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "rb", "java", "kt", "swift", "c",
    "h", "cc", "cpp", "hpp", "cs", "dart",
];

/// A backup copy of one is one.
pub(crate) fn is_secret_name(name: &str) -> bool {
    // Windows drops trailing dots and spaces.
    let name = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    let bare = termoth_redact::without_backup_endings(&name);
    holds_secrets(&name) || holds_secrets(bare)
}

/// `name` is lowercase.
fn holds_secrets(name: &str) -> bool {
    let (stem, rest) = name.split_once('.').unwrap_or((name, ""));
    let data = rest
        .rsplit('.')
        .next()
        .is_none_or(|ext| !SOURCE.contains(&ext));
    matches!(stem, "credentials" | "credential" | "secrets" | "secret") && data
        || matches!(
            name,
            "_netrc"
                | "kubeconfig"
                | "htpasswd"
                | "id_rsa"
                | "id_dsa"
                | "id_ecdsa"
                | "id_ed25519"
                | "auth.json"
                | "token.json"
        )
        || name.contains(".tfstate")
        || name.starts_with("client_secret")
        || [
            ".tfvars",
            ".tfvars.json",
            ".keystore",
            ".ppk",
            ".kdbx",
            ".kubeconfig",
        ]
        .iter()
        .any(|end| name.ends_with(end))
        || name.ends_with(".json")
            && ["service-account", "service_account", "serviceaccount"]
                .iter()
                .any(|part| name.contains(part))
}
