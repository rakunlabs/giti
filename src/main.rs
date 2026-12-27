mod app;
mod git;
mod graph;
mod highlight;
mod ui;

use std::io::{stdin, stdout};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Result, bail};
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, enable_raw_mode};

const HELP: &str = "\
giti - a Git client for the terminal

Usage: giti [PATH]

PATH is any folder in a repository. It defaults to the current folder.

Options:
  -h, --help       Show this help
  -V, --version    Show the version
      --licenses   Show the licenses of the bundled syntax definitions";

fn main() -> Result<()> {
    let mut path = None;
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{HELP}");
                return Ok(());
            }
            Some("-V" | "--version") => {
                println!("giti {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some("--licenses") => {
                println!("{}", two_face::acknowledgement::listing().to_md());
                return Ok(());
            }
            Some(flag) if flag.starts_with('-') => bail!("unknown option {flag}, see giti --help"),
            _ if path.is_some() => bail!("expected one path, see giti --help"),
            _ => path = Some(PathBuf::from(arg)),
        }
    }
    let repo = git::Repo::open(&path.unwrap_or_else(|| ".".into()))?;

    let mut terminal = ratatui::try_init()?;
    let restore = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(stdout(), DisableMouseCapture);
        restore(info);
    }));
    let result = execute!(stdout(), EnableMouseCapture)
        .map_err(Into::into)
        .and_then(|()| run(&mut terminal, repo));
    let _ = execute!(stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

/// Lets another program use the terminal without losing keys to our input thread.
#[derive(Default)]
struct InputGate {
    paused: AtomicBool,
    reading: Mutex<()>,
}

impl InputGate {
    fn read(&self) -> std::io::Result<Option<crossterm::event::Event>> {
        if self.paused.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
            return Ok(None);
        }
        let _reading = self.reading.lock().unwrap();
        if crossterm::event::poll(Duration::from_millis(100))? {
            return crossterm::event::read().map(Some);
        }
        Ok(None)
    }

    fn pause<T>(&self, run: impl FnOnce() -> T) -> T {
        self.paused.store(true, Ordering::SeqCst);
        let reading = self.reading.lock().unwrap();
        let result = run();
        drop(reading);
        self.paused.store(false, Ordering::SeqCst);
        result
    }
}

/// Runs git in the terminal and returns whether it succeeded.
fn run_in_terminal(
    terminal: &mut ratatui::DefaultTerminal,
    repo: &git::Repo,
    operation: &git::Operation,
) -> Result<bool> {
    execute!(stdout(), DisableMouseCapture)?;
    ratatui::restore();
    // Ctrl+C should stop git or a hook, not giti.
    let interrupt = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::default())?;
    println!("git {}", operation.args.join(" "));
    let lock = repo.lock();
    let status = repo.command(operation).status();
    drop(lock);
    let succeeded = matches!(&status, Ok(status) if status.success());
    if !succeeded {
        if let Err(e) = status {
            println!("could not run git: {e}");
        }
        println!(
            "\ngit {} did not finish. Press enter to go back to giti.",
            operation.args[0]
        );
        let _ = stdin().read_line(&mut String::new());
    }
    signal_hook::low_level::unregister(interrupt);
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, EnableMouseCapture)?;
    terminal.clear()?;
    Ok(succeeded)
}

fn run(terminal: &mut ratatui::DefaultTerminal, repo: git::Repo) -> Result<()> {
    let (sender, receiver) = mpsc::channel();
    let input = sender.clone();
    let gate = Arc::new(InputGate::default());
    let input_gate = gate.clone();
    std::thread::spawn(move || {
        while let Ok(event) = input_gate.read() {
            if let Some(event) = event
                && input.send(app::Event::Input(event)).is_err()
            {
                break;
            }
        }
    });

    let mut app = app::App::new(repo, sender);
    app.reload();
    while !app.quit {
        terminal.draw(|frame| ui::draw(frame, &mut app))?;
        app.handle(receiver.recv()?);
        // Redraw once for everything that has already arrived.
        while let Ok(event) = receiver.try_recv() {
            app.handle(event);
        }
        if let Some(operation) = app.terminal.take() {
            let succeeded = gate.pause(|| run_in_terminal(terminal, &app.repo, &operation))?;
            app.finish(operation, succeeded);
        }
        app.request_detail();
        if let Some(text) = app.clipboard.take() {
            execute!(
                stdout(),
                crossterm::clipboard::CopyToClipboard::to_clipboard_from(text)
            )?;
        }
    }
    Ok(())
}
