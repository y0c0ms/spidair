//! The helper's lazy start (VM-190): the helper process is started when voice is turned on and never before, and it is
//! stopped when voice is turned off (VM-191). The process itself is behind [`HelperProcess`]: this module holds no
//! I/O, so the policy is tested with a counting fake. The spawn path of the engine is not on this branch yet.

/// The helper process as the gate needs it: start it, stop it.
pub trait HelperProcess {
    /// Starts the process.
    ///
    /// # Errors
    /// When the process cannot be started (the message names the cause for the strip's notice).
    fn start(&mut self) -> Result<(), String>;

    /// Stops the process; a process that is not running is left alone.
    fn stop(&mut self);
}

/// Starts and stops the helper process with voice (VM-190, VM-191). A new gate has voice off and no process.
#[derive(Debug)]
pub struct HelperGate<P: HelperProcess> {
    process: P,
    running: bool,
}

impl<P: HelperProcess> HelperGate<P> {
    /// A gate around `process`, with voice off: the process is not started.
    #[must_use]
    pub fn new(process: P) -> Self {
        Self {
            process,
            running: false,
        }
    }

    /// Voice on starts the process (once); voice off stops it. A start that fails leaves the process not running.
    ///
    /// # Errors
    /// When the process cannot be started (voice stays off).
    pub fn set_voice(&mut self, on: bool) -> Result<(), String> {
        if on {
            if !self.running {
                self.process.start()?;
                self.running = true;
            }
        } else if self.running {
            self.process.stop();
            self.running = false;
        }
        Ok(())
    }

    /// Whether the process is running.
    #[must_use]
    pub fn running(&self) -> bool {
        self.running
    }

    /// The process (read only: a test reads its counts).
    #[must_use]
    pub fn process(&self) -> &P {
        &self.process
    }
}
