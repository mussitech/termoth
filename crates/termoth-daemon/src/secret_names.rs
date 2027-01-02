//! The names of files and folders that usually hold secrets. Nothing reads or writes one without
//! the person's or another agent's say.
//!
//! shortcut: names only, grow the list when one is missing.

/// Extensions of data files, as opposed to source code about secrets.
const DATA: [&str; 10] = [
    "json",
    "yaml",
    "yml",
    "toml",
    "txt",
    "env",
    "ini",
    "xml",
    "properties",
    "enc",
];

pub(crate) fn is_secret_name(name: &str) -> bool {
    // Windows drops trailing dots and spaces.
    let name = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    let (stem, rest) = name.split_once('.').unwrap_or((&name, ""));
    let data = rest.is_empty()
        || rest
            .rsplit('.')
            .next()
            .is_some_and(|ext| DATA.contains(&ext));
    matches!(stem, "credentials" | "credential" | "secrets" | "secret") && data
        || matches!(
            name.as_str(),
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
