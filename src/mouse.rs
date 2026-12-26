//! Hatari's window on the X display, and the mouse events sent to it. They go to that window
//! alone: the pointer of whoever sits at the display does not move.

use std::error::Error;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ButtonPressEvent, ConnectionExt,
    ENTER_NOTIFY_EVENT, EnterNotifyEvent, EventMask, KeyButMask, MOTION_NOTIFY_EVENT, Motion,
    MotionNotifyEvent, NotifyDetail, NotifyMode, Window,
};
use x11rb::rust_connection::RustConnection;

pub struct Mouse {
    display: RustConnection,
    root: Window,
    window: Window,
    /// The size of the window.
    size: (i32, i32),
    /// Where the pointer was last told to be in it.
    at: (i32, i32),
}

impl Mouse {
    /// Find the window of a process, with the pointer told to be in its middle. That is no move
    /// for Hatari, wherever it was before.
    pub fn over(process: u32) -> Result<Mouse, Box<dyn Error + Send + Sync>> {
        let (display, screen) = x11rb::connect(None)?;
        let root = display.setup().roots[screen].root;
        let owner = display.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
        let mut left = vec![root];
        while let Some(window) = left.pop() {
            // A window can go while it is asked.
            let asked = display.get_property(false, window, owner, AtomEnum::CARDINAL, 0, 1)?;
            if let Ok(told) = asked.reply()
                && told.value32().and_then(|mut value| value.next()) == Some(process)
            {
                let size = display.get_geometry(window)?.reply()?;
                let mut mouse = Mouse {
                    display,
                    root,
                    window,
                    size: (size.width.into(), size.height.into()),
                    at: (0, 0),
                };
                mouse.enter()?;
                return Ok(mouse);
            }
            if let Ok(told) = display.query_tree(window)?.reply() {
                left.extend(told.children);
            }
        }
        Err("Hatari has no window on the X display".into())
    }

    fn enter(&mut self) -> Result<(), Box<dyn Error + Send + Sync>> {
        self.at = (self.size.0 / 2, self.size.1 / 2);
        let event = EnterNotifyEvent {
            response_type: ENTER_NOTIFY_EVENT,
            detail: NotifyDetail::NONLINEAR,
            sequence: 0,
            time: x11rb::CURRENT_TIME,
            root: self.root,
            event: self.window,
            child: x11rb::NONE,
            root_x: self.at.0 as i16,
            root_y: self.at.1 as i16,
            event_x: self.at.0 as i16,
            event_y: self.at.1 as i16,
            state: KeyButMask::default(),
            mode: NotifyMode::NORMAL,
            same_screen_focus: 3,
        };
        self.display
            .send_event(false, self.window, EventMask::NO_EVENT, event)?;
        self.moved()
    }

    /// Move by so many pixels of the window, fewer than half its size.
    pub fn by(&mut self, x: i32, y: i32) -> Result<(), Box<dyn Error + Send + Sync>> {
        let within = |at: i32, size: i32| (0..size).contains(&at);
        if !within(self.at.0 + x, self.size.0) || !within(self.at.1 + y, self.size.1) {
            self.enter()?;
        }
        self.at = (self.at.0 + x, self.at.1 + y);
        self.moved()
    }

    fn moved(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        let event = MotionNotifyEvent {
            response_type: MOTION_NOTIFY_EVENT,
            detail: Motion::NORMAL,
            sequence: 0,
            time: x11rb::CURRENT_TIME,
            root: self.root,
            event: self.window,
            child: x11rb::NONE,
            root_x: self.at.0 as i16,
            root_y: self.at.1 as i16,
            event_x: self.at.0 as i16,
            event_y: self.at.1 as i16,
            state: KeyButMask::default(),
            same_screen: true,
        };
        self.display
            .send_event(false, self.window, EventMask::NO_EVENT, event)?;
        Ok(self.display.flush()?)
    }

    /// Wait until the display has sent Hatari the events. The answer to a first question can leave
    /// before them, and the second question is read only once they have left.
    pub fn arrived(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        for _ in 0..2 {
            self.display.get_input_focus()?.reply()?;
        }
        Ok(())
    }

    /// Press or release a button, by its number on X.
    pub fn button(&self, number: u8, down: bool) -> Result<(), Box<dyn Error + Send + Sync>> {
        let event = ButtonPressEvent {
            response_type: if down {
                BUTTON_PRESS_EVENT
            } else {
                BUTTON_RELEASE_EVENT
            },
            detail: number,
            sequence: 0,
            time: x11rb::CURRENT_TIME,
            root: self.root,
            event: self.window,
            child: x11rb::NONE,
            root_x: self.at.0 as i16,
            root_y: self.at.1 as i16,
            event_x: self.at.0 as i16,
            event_y: self.at.1 as i16,
            state: KeyButMask::default(),
            same_screen: true,
        };
        self.display
            .send_event(false, self.window, EventMask::NO_EVENT, event)?;
        // The display drops what it has not read of a connection that closes: a release that is
        // lost leaves the button down.
        self.display.get_input_focus()?.reply()?;
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use x11rb::protocol::xproto::Setup;
    use x11rb::rust_connection::DefaultStream;

    use super::*;

    /// A mouse on a display that is the other end of this stream.
    pub fn faked() -> (Mouse, UnixStream) {
        let (ours, server) = UnixStream::pair().unwrap();
        let (stream, _) = DefaultStream::from_unix_stream(ours).unwrap();
        let setup = Setup {
            resource_id_mask: 0xffff,
            ..Setup::default()
        };
        let mouse = Mouse {
            display: RustConnection::for_connected_stream(stream, setup).unwrap(),
            root: 1,
            window: 2,
            size: (640, 400),
            at: (320, 200),
        };
        (mouse, server)
    }

    #[test]
    fn a_button_is_sent_only_once_the_display_has_taken_it() {
        let (mouse, mut server) = faked();
        let (told, sent) = mpsc::channel();
        thread::spawn(move || told.send(mouse.button(1, false).is_ok()));
        // The event, of 44 bytes, then a question, of 4: the server has read the one when it
        // answers the other.
        let mut asked = [0; 44];
        server.read_exact(&mut asked).unwrap();
        let early = sent.recv_timeout(Duration::from_millis(200));
        assert!(early.is_err(), "sent, and the display may not have read it");
        server.read_exact(&mut asked[..4]).unwrap();
        let mut answer = [0; 32];
        (answer[0], answer[2]) = (1, 2);
        server.write_all(&answer).unwrap();
        assert_eq!(sent.recv_timeout(Duration::from_secs(5)), Ok(true));
    }
}
