mod app;
mod ci;
mod cleanup;
mod git;
mod launcher;
mod limits;
mod pricing;
mod settings;
mod sources;
mod summary;
mod transcript;
mod ui;

use app::{App, Mode, FIELDS, MODEL_FIELD};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};

const REFRESH: Duration = Duration::from_secs(1);

fn main() -> anyhow::Result<()> {
    // --popup: quit after jumping to a session (for `tmux display-popup -E agentdeck --popup`).
    let popup = std::env::args().any(|a| a == "--popup");
    let mut app = App::new(popup);
    app.refresh();

    let mut terminal = ratatui::init();
    let res = run(&mut terminal, &mut app);
    ratatui::restore();
    res
}

fn run(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> anyhow::Result<()> {
    let mut last = Instant::now();
    loop {
        terminal.draw(|f| ui::draw(f, app))?;
        let timeout = REFRESH.saturating_sub(last.elapsed());
        if event::poll(timeout)? {
            if let Event::Key(k) = event::read()? {
                if k.kind != KeyEventKind::Press {
                    continue;
                }
                app.message = None;
                if matches!(app.mode, Mode::Search { .. }) {
                    if handle_search_key(app, k) {
                        return Ok(());
                    }
                    continue;
                }
                if !matches!(app.mode, Mode::Normal) {
                    handle_form_key(app, k);
                    continue;
                }
                match k.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
                    KeyCode::Char('j') | KeyCode::Down => app.move_by(1),
                    KeyCode::Char('k') | KeyCode::Up => app.move_by(-1),
                    KeyCode::PageDown => app.move_by(10),
                    KeyCode::PageUp => app.move_by(-10),
                    KeyCode::Char('g') => app.toggle_grouping(),
                    KeyCode::Char('h') | KeyCode::Left => app.collapse(),
                    KeyCode::Char('l') | KeyCode::Right => app.expand(),
                    KeyCode::Char('e') => app.toggle_ended(),
                    KeyCode::Char('u') => app.show_links = !app.show_links,
                    KeyCode::Char('n') => app.start_launch(),
                    KeyCode::Char('/') => app.start_search(),
                    KeyCode::Char('r') => {
                        app.ci.poke();
                        app.refresh()
                    }
                    KeyCode::Char('x') => app.start_end(false),
                    KeyCode::Char('X') => app.start_end(true),
                    KeyCode::Enter => {
                        if app.jump() && app.popup {
                            return Ok(());
                        }
                        if app.selected_session().is_none() {
                            app.expand();
                        }
                    }
                    _ => {}
                }
            }
        }
        if last.elapsed() >= REFRESH {
            app.refresh();
            last = Instant::now();
        }
    }
}

/// Keys while `/` search is open. Returns true to quit (jumped from the popup).
fn handle_search_key(app: &mut App, k: KeyEvent) -> bool {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match k.code {
        KeyCode::Esc => app.end_search(),
        KeyCode::Char('c') if ctrl => return true,
        KeyCode::Enter => {
            let jumped = app.selected_session().is_some() && app.jump();
            app.end_search();
            return jumped && app.popup;
        }
        KeyCode::Down | KeyCode::Tab => app.move_match(1),
        KeyCode::Char('n') if ctrl => app.move_match(1),
        KeyCode::Up | KeyCode::BackTab => app.move_match(-1),
        KeyCode::Char('p') if ctrl => app.move_match(-1),
        KeyCode::PageDown => app.move_match(10),
        KeyCode::PageUp => app.move_match(-10),
        KeyCode::Backspace => app.edit_search(|q| {
            q.pop();
        }),
        KeyCode::Char('u') if ctrl => app.edit_search(String::clear),
        KeyCode::Char(c) if !ctrl => app.edit_search(|q| q.push(c)),
        _ => {}
    }
    false
}

/// Keys while the repo picker or launch form is open. Text input is literal, so
/// navigation uses arrows/Tab/Ctrl-n/p rather than j/k.
fn handle_form_key(app: &mut App, k: KeyEvent) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match &mut app.mode {
        Mode::Normal | Mode::Search { .. } => {}
        Mode::Confirm(_) => match k.code {
            KeyCode::Char('y') | KeyCode::Enter => app.confirm_end(),
            KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::Normal,
            _ => {}
        },
        Mode::PickRepo { filter, selected } => match k.code {
            KeyCode::Esc => app.mode = Mode::Normal,
            KeyCode::Enter => app.pick_repo(),
            KeyCode::Down | KeyCode::Tab => *selected += 1,
            KeyCode::Char('n') if ctrl => *selected += 1,
            KeyCode::Up | KeyCode::BackTab => *selected = selected.saturating_sub(1),
            KeyCode::Char('p') if ctrl => *selected = selected.saturating_sub(1),
            KeyCode::Backspace => {
                filter.pop();
                *selected = 0;
            }
            KeyCode::Char('u') if ctrl => {
                filter.clear();
                *selected = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                filter.push(c);
                *selected = 0;
            }
            _ => {}
        },
        Mode::Launch(form) if form.focus == MODEL_FIELD && matches!(k.code, KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')) => {
            form.cycle_model(if k.code == KeyCode::Left { -1 } else { 1 });
        }
        // the selector takes no text
        Mode::Launch(form) if form.focus == MODEL_FIELD && matches!(k.code, KeyCode::Char(_) | KeyCode::Backspace) && !ctrl => {}
        Mode::Launch(form) => match k.code {
            KeyCode::Esc => app.start_launch(),
            KeyCode::Enter => app.submit_launch(),
            KeyCode::Tab | KeyCode::Down => form.focus = (form.focus + 1) % FIELDS.len(),
            KeyCode::BackTab | KeyCode::Up => form.focus = (form.focus + FIELDS.len() - 1) % FIELDS.len(),
            KeyCode::Backspace => {
                form.fields[form.focus].pop();
            }
            KeyCode::Char('u') if ctrl => form.fields[form.focus].clear(),
            KeyCode::Char(c) if !ctrl => {
                form.fields[form.focus].push(c);
                form.error = None;
            }
            _ => {}
        },
    }
    // keep the picker cursor inside the filtered list
    if let Mode::PickRepo { filter, selected } = &app.mode {
        let n = app.filtered_repos(filter).len();
        let clamped = (*selected).min(n.saturating_sub(1));
        if let Mode::PickRepo { selected, .. } = &mut app.mode {
            *selected = clamped;
        }
    }
}
