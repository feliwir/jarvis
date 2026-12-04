//! A program shown inside another's window, then moved out of it: two
//! hosts in this process play the window and the desktop, and a program
//! built on the toolkit runs on a thread of its own.

use std::time::{Duration, Instant};

use ui::host::{GuestInput, Host, Status};
use ui::*;

/// Counts clicks on its button, and says so in its title.
struct Counter {
    clicks: u32,
}

#[derive(Clone, Debug)]
enum Message {
    Click,
}

impl App for Counter {
    type Message = Message;

    fn title(&self) -> String {
        format!("clicks: {}", self.clicks)
    }

    fn update(&mut self, Message::Click: Message) {
        self.clicks += 1;
    }

    fn view(&self) -> Element<Message> {
        column(
            0.0,
            vec![
                title_bar(self.title()),
                button("Click", Some(Message::Click)).el(),
            ],
        )
        .el()
    }

    fn size(&self) -> (u32, u32) {
        (200, 150)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (120, 80)
    }
}

/// Polls both hosts until `done`, or fails after a while.
fn until(hosts: &mut [&mut Host], what: &str, mut done: impl FnMut(&[&mut Host]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(hosts) {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        for host in hosts.iter_mut() {
            host.poll();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_program_is_shown_inside_and_moves_out_as_it_was() {
    let runtime = std::env::temp_dir().join(format!("ui-host-{}", std::process::id()));
    std::fs::create_dir_all(&runtime).unwrap();
    // SAFETY: before any other thread starts.
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", &runtime) };
    let mut chat = Host::new().unwrap();
    let mut desktop = Host::plain().unwrap();
    let (shown, display) = chat.listen().unwrap();
    let (moved, desktop_display) = desktop.listen().unwrap();
    // SAFETY: still before any other thread starts.
    unsafe { std::env::set_var("WAYLAND_DISPLAY", &display) };
    let program = std::thread::spawn(|| ui::wayland::run(Counter { clicks: 0 }));

    until(&mut [&mut chat], "the program shows", |h| {
        h[0].status(shown) == Status::Shown
    });
    assert!(chat.can_move(shown));
    assert_eq!(chat.image(shown).unwrap().size(), Size::new(120.0, 80.0));

    // A click on its button, through the chat.
    for input in [
        GuestInput::Pointer(Some(Point::new(16.0, 12.0))),
        GuestInput::Focus(true),
        GuestInput::Button(true),
        GuestInput::Button(false),
    ] {
        chat.input(shown, input);
    }
    until(&mut [&mut chat], "the click counts", |h| {
        h[0].title(shown) == "clicks: 1"
    });

    assert!(chat.move_out(shown, &desktop_display));
    until(&mut [&mut chat, &mut desktop], "the program moves", |h| {
        h[0].status(shown) == Status::Moved && h[1].status(moved) == Status::Shown
    });
    // A window of its own size now, and the same program: one click.
    assert_eq!(
        desktop.image(moved).unwrap().size(),
        Size::new(200.0, 150.0)
    );
    assert_eq!(desktop.title(moved), "clicks: 1");
    // The chat keeps its last picture.
    assert!(chat.image(shown).is_some());

    desktop.close(moved);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !program.is_finished() {
        assert!(Instant::now() < deadline, "the program did not close");
        desktop.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    program.join().unwrap().unwrap();
    std::fs::remove_dir_all(&runtime).unwrap();
}
