use crate::{error::PjiError, util::parse_git_url};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(crate) enum GitProtocol {
    #[serde(rename = "SSH", alias = "Ssh")]
    Ssh,
    #[serde(rename = "HTTP", alias = "Https")]
    Https,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(crate) struct GitURI {
    pub(crate) hostname: String,
    pub(crate) user: String,
    pub(crate) repo: String,
    pub(crate) protocol: GitProtocol,
    pub(crate) uri: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub(crate) struct PjiRepo {
    pub(crate) git_uri: GitURI,
    pub(crate) dir: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) create_time: DateTime<Utc>,
    pub(crate) last_open_time: DateTime<Utc>,
    /// How often the repository was opened through pji.
    ///
    /// `serde(default)` keeps metadata written by older versions loadable, so
    /// no format version bump or migration is needed; those repositories simply
    /// start counting from zero.
    #[serde(default)]
    pub(crate) open_count: u64,
}

impl PjiRepo {
    pub(crate) fn try_new(repo_uri: &str, root: &Path) -> Result<Self, PjiError> {
        let git_uri =
            parse_git_url(repo_uri).ok_or_else(|| PjiError::InvalidGitUrl(repo_uri.to_string()))?;
        let mut repo_dir = root.join(&git_uri.hostname);
        for segment in git_uri.user.split('/') {
            repo_dir.push(segment);
        }
        repo_dir.push(&git_uri.repo);
        Ok(Self {
            git_uri,
            dir: repo_dir,
            root: root.to_path_buf(),
            create_time: Utc::now(),
            last_open_time: Utc::now(),
            open_count: 0,
        })
    }

    /// Record that the repository was opened. This is the single write point
    /// for both usage signals, so they can never drift apart.
    pub(crate) fn record_open(&mut self) {
        self.last_open_time = Utc::now();
        self.open_count = self.open_count.saturating_add(1);
    }
}
