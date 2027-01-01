#![forbid(unsafe_code)]

//! Linear-time secret redaction and destructive command/path risk classification.
//!
//! All regex matching runs on `regex-automata` finite automata (ReDoS-immune),
//! accelerated by an `aho-corasick` prefilter on the common path.

mod pieces;
mod redactor;
mod risk;

pub use pieces::{MarkedKind, TextPiece, display_pieces, has_marked_characters, truncate_at_mark};
pub use redactor::{
    CustomRule, RedactionFinding, RedactionReport, Redactor, is_redaction_marker,
    is_unsafe_invisible_or_control, sha256_prefix4, strip_terminal_escapes_and_invisibles,
};
pub use risk::{RiskAssessment, RiskCategory, RiskClassifier, RiskFinding, RiskLevel};

/// Errors returned while constructing redaction or risk-classification automata.
#[derive(Debug, thiserror::Error)]
pub enum RedactError {
    #[error("invalid custom rule kind `{0}`: must be non-empty ASCII alphanumeric, `_`, or `-`")]
    InvalidRuleKind(String),
    #[error("failed to compile regex automata: {0}")]
    PatternCompile(#[source] Box<regex_automata::meta::BuildError>),
    #[error("failed to compile aho-corasick prefilter: {0}")]
    PrefilterCompile(#[from] aho_corasick::BuildError),
}

impl From<regex_automata::meta::BuildError> for RedactError {
    fn from(err: regex_automata::meta::BuildError) -> Self {
        Self::PatternCompile(Box::new(err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_all_secret_classes_preserves_plain_text_and_hashes_deterministically()
    -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::with_custom_rules([CustomRule::new(
            "custom_vault",
            r"\bVAULT_[A-Z0-9]{12}\b",
        )
        .with_prefilter_hints(["VAULT_"])])?;

        // Build synthetic fixtures dynamically so no scanner mistakes test fixtures for live keys.
        let aws_key = ["AKIA", "0123456789ABCDEF"].concat();
        let aws_temp = ["ASIA", "FEDCBA9876543210"].concat();
        let aws_bypass = ["AKIA", "9988776655443322"].concat();
        let anthropic_key = ["sk-", "ant-", "api03-abcdefghijklmnopqrstuvwx"].concat();
        let openai_key = ["sk-", "proj-", "0123456789abcdefghijklmnop"].concat();
        let github_token = ["ghp", "_", "0123456789abcdefghij0123456789abcdef"].concat();
        let github_pat = ["github_", "pat_", "11AAAAAA00000000000000_0123456789abcdef"].concat();
        let slack_token = ["xoxb", "-111111111111-222222222222-testslacktoken00"].concat();
        let stripe_key = ["sk_", "live_", "0123456789abcdef01234567"].concat();
        let stripe_rk = ["rk_", "live_", "abcdef0123456789abcdef01"].concat();
        let jwt = [
            "eyJ",
            "hbGciOiJIUzI1NiJ9.",
            "eyJ",
            "zdWIiOiIxMjM0NTY3ODkwIn0.",
            "signature0123456789abcdef",
        ]
        .concat();
        let pem = format!(
            "{} PRIVATE KEY-----\nMIIEfakebase64payload0123456789==\n{} PRIVATE KEY-----",
            "-----BEGIN RSA", "-----END RSA"
        );
        let trunc_pem_body = "MIIEtruncatedbase64secret0123456789==";
        let trunc_pem_line2 = "MIIEtruncatedsecondline9876543210==";
        let trunc_pem = format!(
            "{} PRIVATE KEY-----\n{trunc_pem_body}  \t\n{trunc_pem_line2}",
            "-----BEGIN EC"
        );
        let bearer_secret = "opaqueBearerSecretValue999";
        let json_bearer_spaced = "jsonBearerSecretAlpha99";
        let json_bearer_compact = "jsonBearerSecretBeta88";
        let db_secret = "s3cr3tDbPass!";
        let db_at_secret = "p@ssW0rd@99";
        let mongo_secret = "m0ngoPass99";
        let redis_secret = "r3disPass88";
        let env_secret = "superSecretEnvValue42";
        let env_password = "quotedPassword99";
        let custom_secret = "VAULT_ABCDEF123456";

        let input = format!(
            "hello world\n\
             aws={aws_key} temp={aws_temp}\n\
             anthropic={anthropic_key}\n\
             openai={openai_key}\n\
             gh={github_token} pat={github_pat}\n\
             slack={slack_token}\n\
             stripe={stripe_key} rk={stripe_rk}\n\
             jwt={jwt}\n\
             {pem}\n\
             {trunc_pem}\n\
             Authorization: Bearer {bearer_secret}\n\
             {{\"Authorization\": \"Bearer {json_bearer_spaced}\", \"authorization\":\"Bearer {json_bearer_compact}\"}}\n\
             db=postgres://admin:{db_secret}@db.local:5432/app\n\
             db_at=postgres://user:{db_at_secret}@host/db\n\
             db_bypass=postgres://admin:[REDACTED:x]realPass]@db/app\n\
             mongo=mongodb+srv://svc:{mongo_secret}@cluster.local/db\n\
             cache=redis://:{redis_secret}@cache.local:6379/0\n\
             API_KEY={env_secret}\n\
             PASSWORD=\"{env_password}\"\n\
             API_KEY=\"[REDACTED:fake:0000]{aws_bypass}]\"\n\
             API_KEY=\"abc\\\"RealSecret99\"\n\
             API_KEY='abc\\'RealSingleSecret99'\n\
             DB_PASSWORD=safe#RealSecretPass99 # trailing comment\n\
             DB_PASSWORD=semi;comma,Secret88\n\
             custom={custom_secret}\n\
             safe=TOKEN_EXPIRES_IN=3600\n"
        );

        let report = redactor.redact_with_report(&input);
        let redacted = report.text.as_ref();

        for leaked in [
            aws_key.as_str(),
            aws_temp.as_str(),
            aws_bypass.as_str(),
            "[REDACTED:fake:0000]",
            "realPass",
            anthropic_key.as_str(),
            openai_key.as_str(),
            github_token.as_str(),
            github_pat.as_str(),
            slack_token.as_str(),
            stripe_key.as_str(),
            stripe_rk.as_str(),
            jwt.as_str(),
            "MIIEfakebase64payload0123456789==",
            trunc_pem_body,
            trunc_pem_line2,
            bearer_secret,
            json_bearer_spaced,
            json_bearer_compact,
            db_secret,
            db_at_secret,
            "ssW0rd@99",
            mongo_secret,
            redis_secret,
            env_secret,
            env_password,
            "RealSecret99",
            "RealSingleSecret99",
            "RealSecretPass99",
            "Secret88",
            custom_secret,
        ] {
            assert!(
                !redacted.contains(leaked),
                "secret leaked in output: {leaked}"
            );
        }

        // Exact deterministic 4-char SHA-256 correlation tags.
        let expected_aws_tag = format!("[REDACTED:aws_key:{}]", sha256_prefix4(aws_key.as_bytes()));
        let expected_bearer_tag = format!(
            "Authorization: Bearer [REDACTED:bearer_token:{}]",
            sha256_prefix4(bearer_secret.as_bytes())
        );
        let expected_db_tag = format!(
            "db=postgres://admin:[REDACTED:db_password:{}]@db.local:5432/app",
            sha256_prefix4(db_secret.as_bytes())
        );
        let expected_db_at_tag = format!(
            "db_at=postgres://user:[REDACTED:db_password:{}]@host/db",
            sha256_prefix4(db_at_secret.as_bytes())
        );
        let expected_custom_tag = format!(
            "[REDACTED:custom_vault:{}]",
            sha256_prefix4(custom_secret.as_bytes())
        );
        assert!(redacted.contains(&expected_aws_tag));
        assert!(is_redaction_marker(&expected_aws_tag));
        assert!(!is_redaction_marker("[REDACTED:fake:0000]extra]"));
        assert!(redacted.contains(&expected_bearer_tag));
        assert!(redacted.contains(&expected_db_tag));
        assert!(redacted.contains(&expected_db_at_tag));
        assert!(redacted.contains(&expected_custom_tag));

        // Non-secret text and trailing comments are preserved verbatim.
        assert!(redacted.contains("hello world"));
        assert!(redacted.contains("# trailing comment"));
        assert!(redacted.contains("safe=TOKEN_EXPIRES_IN=3600"));

        // Redaction is idempotent and returns zero-copy Cow::Borrowed on clean text.
        let second_pass = redactor.redact(redacted);
        assert_eq!(second_pass.as_ref(), redacted);
        assert!(matches!(
            redactor.redact("plain shell output: 42 rows"),
            std::borrow::Cow::Borrowed(_)
        ));

        // Collapsed-display redaction catches glued/back-to-back tokens and spaceless Bearer.
        let aws_second = ["AKIA", "9876543210FEDCBA"].concat();
        let glued = format!("prefix{aws_key}{aws_second}Authorization: Bearer0123456789");
        let collapsed_report = redactor.redact_collapsed_with_report(&glued);
        assert!(!collapsed_report.text.contains(&aws_key));
        assert!(!collapsed_report.text.contains(&aws_second));
        assert!(!collapsed_report.text.contains("0123456789"));
        assert_eq!(collapsed_report.findings.len(), 3);

        Ok(())
    }

    #[test]
    fn adversarial_repetitive_input_completes_linearly() -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::new()?;
        let filler = "a".repeat(200_000);
        let adversarial = format!(
            "{} PRIVATE KEY-----{filler}\nAuthorization: Bearer {filler}\nAPI_KEY={filler}\neyJ{filler}",
            "-----BEGIN RSA"
        );

        let report = redactor.redact_with_report(&adversarial);
        assert!(report.text.contains("[REDACTED:pem_private_key:"));
        assert!(report.text.contains("[REDACTED:bearer_token:"));
        assert!(report.text.contains("[REDACTED:env_secret:"));
        assert_eq!(report.findings.len(), 3);
        assert!(report.text.len() < adversarial.len());

        // Collapsed-display reprobe scan stays strictly linear under adversarial trigger density.
        let env_flood = "API_KEY=a".repeat(50_000);
        let env_flood_report = redactor.redact_collapsed_with_report(&env_flood);
        assert_eq!(env_flood_report.findings.len(), 1);
        assert!(
            env_flood_report
                .text
                .starts_with("API_KEY=[REDACTED:env_secret:")
        );

        let jwt_flood = "eyJ".repeat(50_000);
        let jwt_flood_report = redactor.redact_collapsed_with_report(&jwt_flood);
        assert!(jwt_flood_report.findings.is_empty());

        // Zero-width custom rule must terminate cleanly without looping on empty matches.
        let empty_rule_redactor = Redactor::with_custom_rules([CustomRule::new("empty", r"a*")])?;
        let hello_report = empty_rule_redactor.redact_collapsed_with_report("hello");
        assert!(hello_report.findings.is_empty());
        assert_eq!(hello_report.text.as_ref(), "hello");
        let ab_report = empty_rule_redactor.redact_collapsed_with_report("ab");
        assert_eq!(ab_report.findings.len(), 1);
        assert_eq!(
            ab_report.text.as_ref(),
            format!("[REDACTED:empty:{}]b", sha256_prefix4(b"a"))
        );

        // Explicit NFA size limit rejects untrusted custom rules that blow compile memory.
        let oversized_rule = CustomRule::new("oversized", r"\w{1000}");
        assert!(matches!(
            Redactor::with_custom_rules([oversized_rule]),
            Err(RedactError::PatternCompile(_))
        ));

        Ok(())
    }

    #[test]
    fn risk_classifier_distinguishes_critical_elevated_and_safe_inputs()
    -> Result<(), Box<dyn std::error::Error>> {
        let classifier = RiskClassifier::new()?;

        for critical_cmd in [
            "rm -rf /tmp/build",
            "rm -rfv /",
            "rm -frv /",
            "rm -rfi /",
            "rm -r -v -f /",
            "rm -r /tmp -f",
            "rm --recursive --force /tmp/build",
            "'rm' -rf /",
            "\"rm\" -rf /",
            "rm \\\n -rf /",
            r"Remove-Item -Force -Recurse C:\tmp",
            r"Remove-Item -Recurse -Force C:\tmp",
            "git push --force origin main",
            "git --no-pager push --force",
            "git -C dir push -f;",
            "git push -uf",
            "git push --force=true",
            "git push origin +main",
            "\"git\" push --force",
            "psql -c 'DROP TABLE users;'",
            "psql -c 'DROP DATABASE production;'",
            "psql -c 'TRUNCATE users;'",
            "chmod 777 /var/www/app",
            "chmod --recursive 777 /var/www/app",
            "chmod 4777 /usr/local/bin/app",
            "chmod 666 secret.txt",
            "chmod --reference=ref .env",
            "chmod --reference ref .env",
            "cat /dev/zero > /dev/sda",
            "cat /dev/zero > /dev/fd/../sda",
            "cat /dev/zero > /dev/./sda",
            "cat /dev/zero > /dev//sda",
            "cat /dev/zero > //dev/sda",
            "cat /dev/zero > /tmp/../dev/sda",
            "dd if=/dev/zero of=\"/dev/sda\"",
            r"dd if=/dev/zero of=\\?\PhysicalDrive0",
            r#"dd if=/dev/zero of="\\?\PhysicalDrive0""#,
            r#"dd if=/dev/zero of="\\.\PhysicalDrive0""#,
            r#"echo x > "\\.\PhysicalDrive0""#,
            "echo SECRET=1234 > .env",
            "sed -i 's/foo/bar/' .env",
            "echo ssh-ed25519_key >> .ssh/authorized_keys",
            "terraform apply -auto-approve",
            "npm run deploy:prod",
            "sudo -u root FOO=1 bash -lc 'rm -rf /'",
            "env -S \"bash -c 'rm -rf /'\"",
            "bash -oe pipefail -c 'rm -rf /'",
            "fish -c'rm -rf /'",
            "pwsh -EncodedCommand cgBtACAALQByAGYAIAAvAA==",
            // UTF-16LE `rm -rf /\0` (embedded/trailing NUL must not defeat Base64 inspection).
            "pwsh -EncodedCommand cgBtACAALQByAGYAIAAvAAAA",
            r#"bash -c 'echo "$(rm -rf /)"'"#,
            r#"bash -c 'echo "`rm -rf /`"'"#,
            "bash -c '(rm -rf /)'",
            "pwsh -c '& { rm -rf / }'",
            "pwsh -c '&{rm -rf /}'",
            "env -S '&{rm -rf /}'",
            r#"echo 'a\'"b c" && rm -rf /"#,
            r#"echo \\"a b" > .env"#,
            r#"rm \\"a b" -rf /"#,
            "eval 'rm -rf /'",
            "exec rm -rf /",
            "exec -a fake -lc rm -rf /",
            "git --attr-source HEAD push --force",
            "chmod 00777 /tmp/public.txt",
            "chmod 00777 .env",
            "xargs -J % rm -rf %",
        ] {
            let verdict = classifier.classify_command(critical_cmd);
            assert_eq!(
                verdict.level,
                RiskLevel::Critical,
                "expected Critical for `{critical_cmd}`, got {verdict:?}"
            );
            assert!(verdict.primary_reason().is_some());
        }

        for elevated_cmd in [
            "git push --force-with-lease origin feat/test",
            "curl -fsSL https://example.com/install.sh | sh",
            "curl -fsSL https://example.com/install.sh | zsh",
            "bash <(curl -fsSL https://example.com/install.sh)",
        ] {
            let verdict = classifier.classify_command(elevated_cmd);
            assert_eq!(
                verdict.level,
                RiskLevel::Elevated,
                "expected Elevated for `{elevated_cmd}`, got {verdict:?}"
            );
        }

        for safe_cmd in [
            "git status",
            "ls -la src/",
            "cargo check --workspace",
            "cat README.md",
            "echo FOO=1 > .env.example",
            "echo FOO=1 > .env.sample",
            "echo FOO=1 > .env.template",
            "sed -i 's/foo/bar/' .env.example",
            "git commit -m \"deploy docs to production\"",
            "git commit -m 'a'\\''b; DROP TABLE users;'",
            r#"bash -c 'echo "\$(rm -rf /)"'"#,
            "dd if=/dev/zero of=/dev/null bs=1M count=1",
            "echo ok > /dev/fd/3",
        ] {
            let verdict = classifier.classify_command(safe_cmd);
            assert!(
                verdict.is_safe(),
                "expected Normal for `{safe_cmd}`, got {verdict:?}"
            );
        }

        for critical_argv in [
            &["sudo", "-u", "root", "FOO=1", "bash", "-lc", "rm -rf /"][..],
            &["sudo", "-s", "rm -rf /"][..],
            &["sudo", "--", "FOO=1", "rm", "-rf", "/"][..],
            &["sudo", "-c", "staff", "rm", "-rf", "/"][..],
            &["sudo", "--us", "root", "rm", "-rf", "/"][..],
            &["env", "-S", "bash -c 'rm -rf /'"][..],
            &["env", "--split", "bash -c 'rm -rf /'"][..],
            &["env", "-S", "sh", "-c", "echo 'x' \"y\"; rm -rf /"][..],
            &["fish", "-crm -rf /"][..],
            &["fish", "--com", "rm -rf /"][..],
            &["bash", "-oe", "pipefail", "-c", "rm -rf /"][..],
            &["sh", "-coerrexit", "rm -rf /"][..],
            &["zsh", "-c", "-oextendedglob", "rm -rf /"][..],
            &["cmd", "/d/c", "rm -rf /"][..],
            &["cmd", "/r", "rm -rf /"][..],
            &["cmd", "/D/R", "rm -rf /"][..],
            &["pwsh", "-EncodedCommand", "cgBtACAALQByAGYAIAAvAA=="][..],
            &["pwsh", "-EncodedCommand", "cgBtACAALQByAGYAIAAvAAAA"][..],
            &["pwsh", "-Exec", "Bypass", "-Command", "rm -rf /"][..],
            &["pwsh", "-CommandWithArgs", "Remove-Item -r -fo /tmp/x"][..],
            &["pwsh", "-cwa", "del -r -fo /tmp/x"][..],
        ] {
            let verdict = classifier.classify_argv(critical_argv);
            assert_eq!(
                verdict.level,
                RiskLevel::Critical,
                "expected Critical for argv {critical_argv:?}, got {verdict:?}"
            );
        }
        assert!(classifier.classify_argv(&["git", "status"]).is_safe());
        assert!(
            classifier
                .classify_argv(&["git", "commit", "-m", "a'b; DROP TABLE users;"])
                .is_safe()
        );

        // Adversarial linear-time quote stripping: repeated `\"` and unclosed quotes must complete
        // in O(n) without quadratic rescanning.
        let escaped_quote_flood = r#"\""#.repeat(200_000);
        assert!(classifier.classify_command(&escaped_quote_flood).is_safe());
        let unclosed_escaped_flood = format!("\"{escaped_quote_flood}");
        assert!(
            classifier
                .classify_command(&unclosed_escaped_flood)
                .is_safe()
        );
        let raw_quote_flood = "\"".repeat(200_000);
        assert!(classifier.classify_command(&raw_quote_flood).is_safe());

        // `env -S` amplification and oversized trailing padding stay bounded and still catch risk.
        let mut env_flood_argv: Vec<&str> = vec!["env"];
        for _ in 0..32 {
            env_flood_argv.push("-S");
            env_flood_argv.push("-i");
        }
        env_flood_argv.push("-S");
        env_flood_argv.push("bash -c 'rm -rf /'");
        assert_eq!(
            classifier.classify_argv(&env_flood_argv).level,
            RiskLevel::Critical
        );

        let trailing_padding = "A".repeat(280 * 1024);
        assert_eq!(
            classifier
                .classify_argv(&[
                    "env",
                    "-S",
                    "bash",
                    "-c",
                    "rm -rf /",
                    trailing_padding.as_str(),
                ])
                .level,
            RiskLevel::Critical
        );

        // Collection-time expansion cap prevents OOM amplification on distinct `env -S` floods
        // and chained `sudo -s` wrappers while still completing instantaneously.
        let medium_padding = "A".repeat(200 * 1024);
        let distinct_env_flags: Vec<String> = (0..1_024).map(|i| format!("-S{i:04}")).collect();
        let mut distinct_env_argv: Vec<&str> = Vec::with_capacity(distinct_env_flags.len() + 2);
        distinct_env_argv.push("env");
        distinct_env_argv.extend(distinct_env_flags.iter().map(String::as_str));
        distinct_env_argv.push(medium_padding.as_str());
        assert_eq!(
            classifier.classify_argv(&distinct_env_argv).level,
            RiskLevel::Elevated
        );

        // Empty-string trailing token floods stay bounded by per-token structural cost.
        let empty_split_tags: Vec<String> = (0..32).map(|i| format!("{i:02}")).collect();
        let mut empty_trailing_argv: Vec<&str> = Vec::with_capacity(1 + 64 + 5_000);
        empty_trailing_argv.push("env");
        for tag in &empty_split_tags {
            empty_trailing_argv.push("-S");
            empty_trailing_argv.push(tag.as_str());
        }
        empty_trailing_argv.resize(empty_trailing_argv.len() + 5_000, "");
        assert_eq!(
            classifier.classify_argv(&empty_trailing_argv).level,
            RiskLevel::Elevated
        );

        // Distinct no-op `-S -u Fk` prefixes must not exhaust `seen_splits` before a later payload.
        let mut noop_env_argv: Vec<String> = vec!["env".to_owned()];
        for i in 0..40 {
            noop_env_argv.push("-S".to_owned());
            noop_env_argv.push(format!("-u F{i}"));
        }
        noop_env_argv.push("-S".to_owned());
        noop_env_argv.push("bash -c 'rm -rf /'".to_owned());
        assert_eq!(
            classifier.classify_argv(&noop_env_argv).level,
            RiskLevel::Critical
        );

        let mut sudo_chain_argv: Vec<&str> = Vec::with_capacity(2_049);
        for _ in 0..1_024 {
            sudo_chain_argv.push("sudo");
            sudo_chain_argv.push("-s");
        }
        sudo_chain_argv.push("rm -rf /");
        assert_eq!(
            classifier.classify_argv(&sudo_chain_argv).level,
            RiskLevel::Critical
        );

        let mut sudo_pad_argv: Vec<&str> = Vec::with_capacity(2_049);
        for _ in 0..1_024 {
            sudo_pad_argv.push("sudo");
            sudo_pad_argv.push("-s");
        }
        sudo_pad_argv.push(trailing_padding.as_str());
        assert_eq!(
            classifier.classify_argv(&sudo_pad_argv).level,
            RiskLevel::Elevated
        );

        // Nested `env -S` branching amplification is capped by the global expansion budget.
        let nested_env = r#"env -S "env -S 'echo ok' -S 'echo ok' -S 'echo ok'" -S "env -S 'echo ok' -S 'echo ok'""#;
        assert!(classifier.classify_command(nested_env).is_safe());

        let oversized_b64 = "A".repeat(260 * 1024);
        assert_eq!(
            classifier
                .classify_argv(&["pwsh", "-EncodedCommand", oversized_b64.as_str()])
                .level,
            RiskLevel::Elevated
        );

        // Multi-line requests. What the reading of the whole text finds keeps its level.
        use RiskLevel::{Critical, Elevated};
        for command in [
            "cd app\nrm -rf /",
            "git status\ngit push --force",
            "echo ok\npsql -c \"DROP TABLE users\"",
        ] {
            let verdict = classifier.classify_command(command);
            assert_eq!(verdict.level, Critical, "for `{command}`: {verdict:?}");
            let named = verdict
                .findings
                .iter()
                .any(|f| f.reason.starts_with("Line "));
            assert!(!named, "for `{command}`: {verdict:?}");
        }
        let cut_argv = ["cmd", "/c", "rm", "-rf", "/", trailing_padding.as_str()];
        assert_eq!(classifier.classify_argv(&cut_argv).level, Critical);

        // What only a line reading finds, or a cut reading, is `Elevated` and says where.
        let unread = "Command was not fully read";
        let elevated = [
            ("# don't\nrm -rf /", "Line 2: "),
            (
                "# don't\ngit push origin \"$(git branch --show-current)\" --force",
                "Line 2: ",
            ),
            ("# don't\ncat img >| /dev/sda", "Line 2: "),
            (
                "# don't\nbash -c \"cd /tmp && sh -c 'rm -rf /'\"",
                "Line 2: ",
            ),
            ("# don't\necho \"a\nb\"; rm -rf /", "Line 3: "),
            (
                "# don't\ngit commit -m \"Fix\n\nBody\" && git push --force origin \"$BRANCH\"",
                "Line 4: ",
            ),
            ("# note \\\nrm \\\n -rf /", "Line 2: "),
            ("echo a\\\\\nrm \\\n-rf /", "Line 2: "),
            ("echo safe \\\r\nrm -rf /", "Line 2: "),
            ("chmod 777 /srv # \\\n--reference=x", "Line 1: "),
            ("cat <<EOF\ndon't\nEOF\nrm -rf /", "Line 4: "),
            (r"echo $'it\'s'; rm -rf /", "Line 1: "),
            (
                "git log # don't\npsql -c $'-- it\\'s old\\n DROP TABLE users'",
                "Line 2: ",
            ),
            ("# don't\n../Deploy-production.sh", "Line 2: "),
            ("# don't\n./deploy.sh : production", "Line 2: "),
            ("# don't\nTerraform destroy -auto-approve", "Line 2: "),
            ("# don't\n/srv/Deploy-production.txt", "Line 2: "),
            ("# don't\ncat disk.img ->/dev/sda", "Line 2: "),
            ("# don't\nLC_ALL=C sort key ->.env", "Line 2: "),
            ("# don't\nX=>.env", "Line 2: "),
            (
                "git log # don't\ndb <<SQL\ndrop table users;\nSQL",
                "Line 3: ",
            ),
            // SQL that ends before the line does: in a word, then in a segment.
            (
                "git log # don't\npsql -c \"DELETE FROM users\" mydb",
                "Line 2: ",
            ),
            (
                "git log # don't\ndb DELETE FROM users && echo ok",
                "Line 2: ",
            ),
            (
                "git log # don't\nmysql -e\"TRUNCATE users\" mydb",
                "Line 2: ",
            ),
            // Text that looks like a command is rated as one.
            (
                "gh workflow run \\\n  .github/workflows/deploy-production.yml",
                "Line 2: ",
            ),
            (
                "psql -c \"DELETE FROM logs\nWHERE created_at < now()\"",
                "Line 1: ",
            ),
            (
                "git commit -m \"Setup\n\nCopy .env.example -> .env before running\"",
                "Line 3: ",
            ),
            (
                "gh pr create --title x --body \"Summary\nDeploy to production is now manual.\"",
                "Line 2: ",
            ),
            ("\n\n# don't\rrm -rf /", "Line 2: "),
            (
                "git commit -m \"Notes\n\ndeploy to production by hand\"",
                "Line 3: ",
            ),
        ]
        .map(|(command, reason)| (command.to_owned(), reason));
        let nested = format!("{}rm -rf /{}", "echo \"$(".repeat(16), ")\"".repeat(16));
        let cut = [
            (nested, unread),
            ("eval eval eval eval ls".to_owned(), unread),
            (
                // Too many continued lines to join, and the first join hides `rm`.
                format!("echo a\\\\\nrm \\\n{}-rf /", "  \\\n".repeat(70)),
                unread,
            ),
            (
                "git reset --hard\neval eval eval eval ls".to_owned(),
                unread,
            ),
            (
                format!("eval '{}' 'rm -rf /'", " ".repeat(256 * 1024)),
                unread,
            ),
            (
                // The line readings spend their expansions long before the last line.
                format!(
                    "# don't\n{}\nrm -rf /",
                    "env -Sa a= a= a= a= a= \\\n".repeat(1_000)
                ),
                "Line 1003: ",
            ),
        ];
        for (command, reason) in elevated.into_iter().chain(cut) {
            let verdict = classifier.classify_command(&command);
            assert_eq!(verdict.level, Elevated, "for `{command:.120}`: {verdict:?}");
            let named = verdict
                .findings
                .iter()
                .any(|f| f.reason.starts_with(reason));
            assert!(named, "for `{command:.120}`: {verdict:?}");
        }
        let nested_argv = classifier.classify_argv(&["sh", "-c", "# don't\nrm -rf /"]);
        assert_eq!(nested_argv.level, Elevated);
        assert!(
            nested_argv
                .primary_reason()
                .is_some_and(|reason| reason.starts_with("Inline script line 2: "))
        );

        let two_lines = classifier.classify_command("# don't\ngit reset --hard\nrm -rf /");
        assert!(
            two_lines
                .primary_reason()
                .is_some_and(|reason| reason.starts_with("Line 3 (and 1 more): "))
        );

        // Everyday multi-line requests stay Normal, and many arrows are read in linear time.
        let arrows = format!("ls\n{}", "->x ".repeat(250_000));
        let long = format!("echo \\\n{}end", "  a \\\n".repeat(70));
        let continued = "docker run --rm \\\n  -v \"$PWD\":/app \\\n  image";
        let after_expansions = format!("{}{continued}", "sh -c 'echo ok'\n".repeat(17));
        for command in [
            "# it's the build\ncargo build # don't skip\nls",
            "git commit -m \"Fix the reader\n\nIt doesn't drop lines; see the notes.\"",
            "python -c \"\nimport os\nprint('ok')\n\"",
            continued,
            after_expansions.as_str(),
            long.as_str(),
            "curl -d '{\n  \"deploy\": \"production\"\n}' https://example.com",
            "git add -A\ngit commit -m \"drop table migration\"",
            arrows.as_str(),
        ] {
            let verdict = classifier.classify_command(command);
            assert!(verdict.is_safe(), "for `{command:.120}`: {verdict:?}");
        }

        for critical_path in [
            ".env",
            ".env/",
            "/srv/app/.env.production",
            concat!("/ho", "me/dev/.ssh/id_ed25519"),
            r"C:\u\id_rsa.",
            r"C:\Users\dev\.aws\credentials",
            r"C:\Users\dev\.aws\credentials:$DATA",
            concat!("/ho", "me/dev/.kube/config"),
            "/u/.kube/./config",
            "/u/.kube/sub/../config",
        ] {
            let verdict = classifier.classify_path_write(critical_path);
            assert_eq!(
                verdict.level,
                RiskLevel::Critical,
                "expected Critical write risk for `{critical_path}`"
            );
        }

        for elevated_path in ["certs/server.pem", "server.pem:$DATA"] {
            assert_eq!(
                classifier.classify_path_write(elevated_path).level,
                RiskLevel::Elevated,
                "expected Elevated write risk for `{elevated_path}`"
            );
        }

        for safe_path in [
            "src/main.rs",
            ".env.example",
            ".env.sample",
            ".env.template",
        ] {
            assert!(
                classifier.classify_path_write(safe_path).is_safe(),
                "expected Normal write risk for `{safe_path}`"
            );
        }

        Ok(())
    }
}
