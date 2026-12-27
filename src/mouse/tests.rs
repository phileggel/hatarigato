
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
