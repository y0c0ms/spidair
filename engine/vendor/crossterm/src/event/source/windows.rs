use std::{collections::VecDeque, time::Duration};

use crossterm_winapi::{Console, Handle, InputRecord};

use crate::event::{
    sys::windows::{parse::MouseButtonsPressed, poll::WinApiPoll},
    Event,
};

#[cfg(feature = "event-stream")]
use crate::event::sys::Waker;
use crate::event::{
    source::EventSource,
    sys::windows::parse::{handle_key_event, handle_mouse_event},
    timeout::PollTimeout,
    InternalEvent,
};

pub(crate) struct WindowsEventSource {
    console: Console,
    poll: WinApiPoll,
    /// Taken from the console and not handed out yet. Empty whenever `try_read` returns `None`: a caller that stops
    /// reading then leaves every later key to the next reader of this console.
    records: VecDeque<InputRecord>,
    surrogate_buffer: Option<u16>,
    mouse_buttons_pressed: MouseButtonsPressed,
}

impl WindowsEventSource {
    pub(crate) fn new() -> std::io::Result<WindowsEventSource> {
        let console = Console::from(Handle::current_in_handle()?);
        Ok(WindowsEventSource {
            console,

            #[cfg(not(feature = "event-stream"))]
            poll: WinApiPoll::new(),
            #[cfg(feature = "event-stream")]
            poll: WinApiPoll::new()?,

            records: VecDeque::new(),
            surrogate_buffer: None,
            mouse_buttons_pressed: MouseButtonsPressed::default(),
        })
    }

    /// The next event of the records taken from the console; a record that is no event is passed over.
    fn next_event(&mut self) -> Option<Event> {
        while let Some(record) = self.records.pop_front() {
            let event = match record {
                InputRecord::KeyEvent(record) => {
                    handle_key_event(record, &mut self.surrogate_buffer)
                }
                InputRecord::MouseEvent(record) => {
                    let mouse_event = handle_mouse_event(record, &self.mouse_buttons_pressed);
                    self.mouse_buttons_pressed = MouseButtonsPressed {
                        left: record.button_state.left_button(),
                        right: record.button_state.right_button(),
                        middle: record.button_state.middle_button(),
                    };

                    mouse_event
                }
                InputRecord::WindowBufferSizeEvent(record) => {
                    // windows starts counting at 0, unix at 1, add one to replicate unix behaviour.
                    Some(Event::Resize(
                        (record.size.x as i32 + 1) as u16,
                        (record.size.y as i32 + 1) as u16,
                    ))
                }
                InputRecord::FocusEvent(record) => {
                    let event = if record.set_focus {
                        Event::FocusGained
                    } else {
                        Event::FocusLost
                    };
                    Some(event)
                }
                _ => None,
            };
            if event.is_some() {
                return event;
            }
        }
        None
    }
}

impl EventSource for WindowsEventSource {
    fn try_read(&mut self, timeout: Option<Duration>) -> std::io::Result<Option<InternalEvent>> {
        let poll_timeout = PollTimeout::new(timeout);

        loop {
            if let Some(event) = self.next_event() {
                return Ok(Some(InternalEvent::Event(event)));
            }

            // Every record that waits is taken in one call: a call goes to the console's own process, and with three of
            // them per record a paste of 100 KB (200,000 records) took 28 s.
            if let Some(true) = self.poll.poll(poll_timeout.leftover())? {
                self.records.extend(self.console.read_console_input()?);
                if let Some(event) = self.next_event() {
                    return Ok(Some(InternalEvent::Event(event)));
                }
            }

            if poll_timeout.elapsed() {
                return Ok(None);
            }
        }
    }

    #[cfg(feature = "event-stream")]
    fn waker(&self) -> Waker {
        self.poll.waker()
    }
}
