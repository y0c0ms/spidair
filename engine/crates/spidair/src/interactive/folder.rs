//! The folder the interactive run works in, and the move into another one. A session that records another folder
//! (`/resume`, the Resume panel) opens here: the run moves into that folder in process, so the tools, the prompt, the
//! hooks and the screen all work in it, and the session continues in its own file. The start's `-c` and `--session` move
//! the run the same way, before it is built (`session_folder::enter`).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use spidair_tui::app::UiRequest;
use spidair_types::Result;

use super::Controls;
use crate::paste_file_host;

/// Where the run works now: the folder, and the directory of its session files (`Config::sessions_dir`). Shared by the
/// clones of [`Controls`], so a move is seen by every holder of the folder.
pub(super) struct Location {
    /// The folder every tool, the footer, the context files and the extensions use.
    pub(super) cwd: PathBuf,
    /// Where this folder's session files are; `None` when the directory is unknown.
    pub(super) sessions_dir: Option<PathBuf>,
}

fn lock(location: &Mutex<Location>) -> MutexGuard<'_, Location> {
    location.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Controls {
    /// The folder the run works in.
    pub(crate) fn cwd(&self) -> PathBuf {
        lock(&self.location).cwd.clone()
    }

    /// The directory of this folder's session files; `None` when it is unknown.
    pub(super) fn sessions_dir(&self) -> Option<PathBuf> {
        lock(&self.location).sessions_dir.clone()
    }

    /// Moves the run into `folder`, an existing directory: the process's folder, the agent's working directory (the tools
    /// and the bash cwd), the system prompt with the folder's context files and skills, the command guard, the hooks and
    /// the verify command, the approvals, the brief, the sessions directory, the edit baselines and the screen's folder.
    /// The checkpoints follow when the session is switched after this (`cmd_rewind::follow_session`). Nothing moves when
    /// the process folder cannot be set. The caller settles the agent first.
    pub(super) fn enter_folder(&self, folder: &Path) -> Result<()> {
        std::env::set_current_dir(folder)?;
        let sessions_dir = self.config.sessions_dir(folder).ok();
        let attachments = sessions_dir.as_deref().map(paste_file_host::attachments_of);
        *lock(&self.location) = Location {
            cwd: folder.to_path_buf(),
            sessions_dir,
        };
        self.agent.set_cwd(folder);
        self.approver.set_cwd(folder);
        if let Some(edit) = &self.edit_hook {
            edit.set_cwd(folder.to_path_buf());
        }
        {
            let mut prompts = self.prompts.lock().unwrap_or_else(PoisonError::into_inner);
            prompts.follow_folder(folder);
            if let Some(wiring) = &prompts.wiring {
                wiring.set_cwd(folder);
                wiring.prompt_starts(&self.agent, &prompts.base_prompt);
            }
        }
        self.ui
            .send(UiRequest::SetFolder {
                cwd: folder.to_path_buf(),
                attachments,
            })
            .ok();
        Ok(())
    }
}
