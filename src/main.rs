mod api;
mod app;
mod audio;
mod config;
mod format;
mod models;
mod ui;

use std::io;
use std::time::{Duration, Instant};

use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use ratatui_image::picker::Picker;

use app::App;
use config::Config;

fn main() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let mut app = App::new(config);

    // Load inboxes on startup
    app.load_inboxes();

    // Terminal setup
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;

    // Query the terminal for font size and graphics protocol support.
    // Must happen after entering the alternate screen but before reading events.
    app.set_picker(create_picker());
    drain_pending_events();

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = run_app(&mut terminal, &mut app);

    // Always restore terminal, even on error
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    if let Err(e) = result {
        eprintln!("Error: {}", e);
        std::process::exit(1);
    }

    Ok(())
}

#[cfg(unix)]
fn get_fd_flags(fd: libc::c_int) -> Option<libc::c_int> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags >= 0 { Some(flags) } else { None }
}

#[cfg(unix)]
fn set_fd_flags(fd: libc::c_int, flags: libc::c_int) {
    let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
}

fn create_picker() -> Picker {
    let mut picker = Picker::from_termios().unwrap_or_else(|_| Picker::new((10, 20)));
    // Workaround for ratatui-image 2.0.1 bug: query_device_attrs() sets O_NONBLOCK
    // on stdin (shared with stdout/stderr on a PTY) and returns early on timeout
    // without restoring fd flags or termios, causing EAGAIN (os error 35) on draw.
    #[cfg(unix)]
    {
        let saved_stdin = get_fd_flags(libc::STDIN_FILENO);
        let saved_stdout = get_fd_flags(libc::STDOUT_FILENO);
        picker.guess_protocol();
        if let Some(flags) = saved_stdin {
            set_fd_flags(libc::STDIN_FILENO, flags);
        }
        if let Some(flags) = saved_stdout {
            set_fd_flags(libc::STDOUT_FILENO, flags);
        }
        let _ = enable_raw_mode();
    }
    #[cfg(not(unix))]
    picker.guess_protocol();
    picker
}

const STARTUP_QUIT_GRACE: Duration = Duration::from_millis(500);

fn drain_pending_events() {
    while let Ok(Some(_)) = poll_event(Duration::ZERO) {}
}

fn poll_event(timeout: Duration) -> io::Result<Option<Event>> {
    match event::poll(timeout) {
        Ok(true) => match event::read() {
            Ok(ev) => Ok(Some(ev)),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                Ok(None)
            }
            Err(e) => Err(e),
        },
        Ok(false) => Ok(None),
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> anyhow::Result<()> {
    let started_at = Instant::now();

    loop {
        terminal.draw(|f| ui::render(f, app))?;

        if app.should_quit {
            return Ok(());
        }

        app.poll_downloads();

        let timeout = if app.needs_fast_poll() {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(200)
        };

        let ignore_quit = started_at.elapsed() < STARTUP_QUIT_GRACE;

        if let Some(Event::Key(key)) = poll_event(timeout)? {
            // Only handle key press events (not release/repeat on Windows)
            if key.kind == KeyEventKind::Press
                && !(ignore_quit && matches!(key.code, KeyCode::Char('q') | KeyCode::Char('Q')))
            {
                app.handle_key(key.code);
            }
        }

        // Drain any additional pending key events so held-down keys coalesce
        // into a single state update (and thus one redraw) per frame.
        while let Some(ev) = poll_event(Duration::ZERO)? {
            if let Event::Key(key) = ev {
                if key.kind == KeyEventKind::Press
                    && !(ignore_quit
                        && matches!(key.code, KeyCode::Char('q') | KeyCode::Char('Q')))
                {
                    app.handle_key(key.code);
                }
            }
        }
    }
}
