//! The line input of this process: one reader for every question and for the line loop, so two readers never compete for
//! the same stdin. The loop reads only while idle, a question only while a run waits for its answer.

use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader, Lines, Stdin};
use tokio::sync::Mutex;

/// Lines of one reader, read through one lock. Reading is cancel-safe, so a read dropped by a `select!` loses nothing.
pub struct LineInput<R>(Mutex<Lines<R>>);

impl<R: AsyncBufRead + Unpin> LineInput<R> {
    /// Reads the lines of `reader`.
    pub fn new(reader: R) -> Self {
        Self(Mutex::new(reader.lines()))
    }

    /// The next line without its line end; `None` at end of input or on a read error.
    pub async fn next_line(&self) -> Option<String> {
        self.0.lock().await.next_line().await.ok().flatten()
    }
}

/// The stdin lines of this process.
pub type StdinLines = LineInput<BufReader<Stdin>>;

/// The shared stdin reader of this process.
pub fn stdin() -> &'static StdinLines {
    static STDIN: std::sync::OnceLock<StdinLines> = std::sync::OnceLock::new();
    STDIN.get_or_init(|| LineInput::new(BufReader::new(tokio::io::stdin())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn questions_and_the_loop_take_turns_on_one_reader() {
        let input = LineInput::new(BufReader::new(&b"y\nsecond\nthird\n"[..]));
        // The approval question reads one line, then the loop reads the next: no line is lost or read twice.
        assert_eq!(input.next_line().await.as_deref(), Some("y"));
        assert_eq!(input.next_line().await.as_deref(), Some("second"));
        assert_eq!(input.next_line().await.as_deref(), Some("third"));
        assert_eq!(input.next_line().await, None, "end of input");
        assert!(std::ptr::eq(stdin(), stdin()), "every caller gets the one stdin reader");
    }
}
