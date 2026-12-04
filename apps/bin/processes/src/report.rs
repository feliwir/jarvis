//! The programs that run as text, without a window (`processes --list`):
//! for a terminal, and for the assistant, which runs it as a tool. It
//! only reads; ending a program stays with the window and the person.

use crate::Processes;

/// At most this many programs are listed; the rest are counted.
const MOST: usize = 40;

/// Prints the list for `app` (already read, with its filter set); the
/// exit code.
pub fn run(app: &Processes) -> i32 {
    match text(app) {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err(problem) => {
            eprintln!("processes: cannot read the list: {problem}");
            1
        }
    }
}

/// The machine's facts as the window's toolbar shows them, then one line
/// per program the filter keeps, in the window's order.
pub fn text(app: &Processes) -> Result<String, String> {
    if let Some(problem) = &app.problem {
        return Err(problem.clone());
    }
    let mut out = app.facts().join(" · ");
    out.push('\n');
    let shown = app.shown();
    if shown.is_empty() {
        out.push_str(&format!(
            "No program's name contains \"{}\".\n",
            app.filter.trim()
        ));
        return Ok(out);
    }
    if !app.filter.trim().is_empty() {
        out.push_str(&format!(
            "{} whose name or id contains \"{}\":\n",
            programs(shown.len()),
            app.filter.trim()
        ));
    }
    for process in shown.iter().take(MOST) {
        let mut line = format!(
            "{} {} (user {})",
            process.pid,
            process.name,
            app.user(process.uid)
        );
        let parent = app.parent_text(process);
        if !parent.is_empty() {
            line.push_str(&format!(", started by {parent}"));
        }
        if !Processes::endable(process.pid) {
            line.push_str(", cannot be ended");
        }
        out.push_str(&line);
        out.push('\n');
    }
    if shown.len() > MOST {
        out.push_str(&format!("…and {} more.\n", shown.len() - MOST));
    }
    Ok(out)
}

/// "1 program", "5 programs".
pub fn programs(count: usize) -> String {
    format!("{count} program{}", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TURN, USUAL, app, machine};

    #[test]
    fn everything_is_listed() {
        let _turn = TURN.lock().unwrap();
        machine(USUAL);
        let app = app();
        assert_eq!(
            text(&app).unwrap(),
            "Up 2 h 05 min · 1.5 GiB free · 16 processors · 5 programs\n\
             7 desktop (user root), started by init (1)\n\
             1 init (user root), cannot be ended\n\
             13 jsh (user user), started by terminal (12)\n\
             12 terminal (user user), started by desktop (7)\n\
             20 vkcube (user user), started by desktop (7)\n"
        );
    }

    #[test]
    fn the_filter_narrows_it() {
        let _turn = TURN.lock().unwrap();
        machine(USUAL);
        let mut app = app();
        app.filter = " CUB ".into();
        assert_eq!(
            text(&app).unwrap(),
            "Up 2 h 05 min · 1.5 GiB free · 16 processors · 5 programs\n\
             1 program whose name or id contains \"CUB\":\n\
             20 vkcube (user user), started by desktop (7)\n"
        );
        app.filter = "calculator".into();
        assert!(
            text(&app)
                .unwrap()
                .ends_with("\nNo program's name contains \"calculator\".\n")
        );
    }

    #[test]
    fn a_long_list_is_cut() {
        let _turn = TURN.lock().unwrap();
        let many: Vec<(u64, u64, &str, u32)> =
            (100..150).map(|pid| (pid, 1, "worker", 1000)).collect();
        machine(&many);
        let text = text(&app()).unwrap();
        assert_eq!(text.lines().count(), 1 + MOST + 1);
        assert!(text.ends_with("\n…and 10 more.\n"));
    }
}
