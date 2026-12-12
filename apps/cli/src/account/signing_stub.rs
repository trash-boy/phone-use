//! Apple ID entry points for a build without iOS signing. Never prompt or touch credentials.

use std::path::Path;

pub(crate) async fn login(_data_dir: &Path, _email: Option<String>) -> anyhow::Result<()> {
    anyhow::bail!("{}", phone_use_l10n::ios_signing_unavailable())
}

pub(crate) async fn reprovision_anisette(_data_dir: &Path) -> anyhow::Result<()> {
    anyhow::bail!("{}", phone_use_l10n::ios_signing_unavailable())
}

pub(crate) async fn confirm_anisette_origin(_data_dir: &Path) -> anyhow::Result<()> {
    anyhow::bail!("{}", phone_use_l10n::ios_signing_unavailable())
}

pub(crate) async fn signed_in(_data_dir: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn apple_id_operations_fail_without_reading_or_writing_the_account() {
        let dir = tempfile::tempdir().unwrap();
        for lang in [phone_use_l10n::Lang::Zh, phone_use_l10n::Lang::En] {
            phone_use_l10n::scope(lang, async {
                let expected = phone_use_l10n::ios_signing_unavailable();
                assert_eq!(login(dir.path(), None).await.unwrap_err().to_string(), expected);
                assert_eq!(reprovision_anisette(dir.path()).await.unwrap_err().to_string(), expected);
                assert_eq!(confirm_anisette_origin(dir.path()).await.unwrap_err().to_string(), expected);
                assert!(!signed_in(dir.path()).await);
            })
            .await;
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
