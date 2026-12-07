//! Checks that SQLite works on Jarvis, as the photo library and contacts
//! use it: several processes writing one database at once (file locks,
//! waiting while another writes), transactions, and full-text search.
//!
//! `sqlite-check FOLDER` makes `FOLDER/check.sqlite` anew, starts
//! [`WRITERS`] copies of itself that each add [`ROWS`] rows in small
//! transactions, waits for them, and checks that every row arrived and
//! that a word search finds them. Prints `sqlite-check: ok` at the end.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use rusqlite::{Connection, params};

const WRITERS: usize = 4;
const ROWS: usize = 200;

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    Ok(db)
}

/// One writer: `ROWS` rows, ten to a transaction.
fn write(path: &Path, writer: usize) -> rusqlite::Result<()> {
    let mut db = open(path)?;
    for chunk in 0..ROWS / 10 {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for i in 0..10 {
            let n = chunk * 10 + i;
            tx.execute(
                "INSERT INTO photos (writer, n, description) VALUES (?1, ?2, ?3)",
                params![
                    writer as i64,
                    n as i64,
                    format!("photo {n} of writer {writer}: a dog on a beach at sunset")
                ],
            )?;
        }
        tx.commit()?;
    }
    Ok(())
}

fn check(folder: &Path) -> Result<(), String> {
    let path = folder.join("check.sqlite");
    for ending in ["", "-journal", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{ending}", path.display()));
    }
    let db = open(&path).map_err(|e| format!("open: {e}"))?;
    let version: String = db
        .query_row("SELECT sqlite_version()", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    println!("sqlite-check: SQLite {version}");
    db.execute_batch(
        "CREATE TABLE photos (id INTEGER PRIMARY KEY, writer INTEGER, n INTEGER, description TEXT);
         CREATE VIRTUAL TABLE photo_text USING fts5(description, content='photos', content_rowid='id');
         CREATE TRIGGER photos_text AFTER INSERT ON photos BEGIN
             INSERT INTO photo_text(rowid, description) VALUES (new.id, new.description);
         END;",
    )
    .map_err(|e| format!("schema: {e}"))?;
    // Jarvis has no /proc/self/exe: then the name it was started by,
    // found on PATH as before.
    let me = std::env::current_exe()
        .ok()
        .or_else(|| std::env::args_os().next().map(Into::into))
        .ok_or("cannot tell how this program was started")?;
    let started = Instant::now();
    let children: Vec<_> = (0..WRITERS)
        .map(|writer| {
            Command::new(&me)
                .arg("--write")
                .arg(writer.to_string())
                .arg(folder)
                .spawn()
                .map_err(|e| format!("start writer {writer}: {e}"))
        })
        .collect::<Result<_, _>>()?;
    // This process reads while they write.
    let mut reads = 0;
    let mut children = children;
    loop {
        let _: i64 = db
            .query_row("SELECT count(*) FROM photos", [], |row| row.get(0))
            .map_err(|e| format!("read while writing: {e}"))?;
        reads += 1;
        let mut running = false;
        for child in &mut children {
            match child.try_wait().map_err(|e| e.to_string())? {
                Some(status) if !status.success() => return Err(format!("a writer: {status}")),
                Some(_) => {}
                None => running = true,
            }
        }
        if !running {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let count: i64 = db
        .query_row("SELECT count(*) FROM photos", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    let found: i64 = db
        .query_row(
            "SELECT count(*) FROM photo_text WHERE photo_text MATCH 'beach AND sunset'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("search: {e}"))?;
    println!(
        "sqlite-check: {WRITERS} writers, {count} rows, {found} found by words, {reads} reads meanwhile, {:?}",
        started.elapsed()
    );
    let want = (WRITERS * ROWS) as i64;
    if count != want || found != want {
        return Err(format!("{count} rows and {found} found, not {want}"));
    }
    let integrity: String = db
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if integrity != "ok" {
        return Err(format!("integrity: {integrity}"));
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 4 && args[1] == "--write" {
        let writer: usize = args[2].parse().expect("a writer's number");
        if let Err(e) = write(&Path::new(&args[3]).join("check.sqlite"), writer) {
            eprintln!("sqlite-check: writer {writer}: {e}");
            std::process::exit(1);
        }
        return;
    }
    let folder = args.get(1).map_or("/tmp", String::as_str);
    match check(Path::new(folder)) {
        Ok(()) => println!("sqlite-check: ok"),
        Err(e) => {
            println!("sqlite-check: {e}");
            std::process::exit(1);
        }
    }
}
