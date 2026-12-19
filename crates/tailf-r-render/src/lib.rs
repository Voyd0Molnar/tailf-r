//! Terminal output. The "ghost" is a dimmed line under the cursor, printed
//! without a newline so the next real line can wipe it.

#![forbid(unsafe_code)]

use std::io::{self, Write};

use crossterm::{
    cursor::MoveToColumn,
    queue,
    terminal::{self, Clear, ClearType},
};
use owo_colors::OwoColorize;
use typed_builder::TypedBuilder;
use unicode_width::UnicodeWidthChar;

use tailf_r_domain::{FileId, LogLine, Prediction, Provenance};

#[derive(TypedBuilder)]
pub struct Renderer {
    tty: bool,
    color: bool,
    ghosts: bool,
    score: bool,
    provenance_markers: bool,
    show_headers: bool,
    #[builder(default)]
    last_header: Option<FileId>,
    #[builder(default)]
    ghost_visible: bool,
    #[builder(default)]
    ghost_cache: Option<String>,
    #[builder(default)]
    printed_anything: bool,
}

/// Terminal width, trusting the kernel first, then $COLUMNS.
pub fn term_width() -> usize {
    terminal::size()
        .ok()
        .map(|(w, _)| w as usize)
        .filter(|w| *w > 0)
        .or_else(|| std::env::var("COLUMNS").ok()?.parse().ok())
        .unwrap_or(100)
        .max(20)
}

/// Run a write; a closed pipe (`| head`) ends the program quietly like tail.
fn guarded(f: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>) {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let r = f(&mut out).and_then(|_| out.flush());
    if let Err(e) = r {
        if e.kind() == io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
    }
}

fn sanitize_for_ghost(s: &str, max_cols: usize) -> String {
    let mut out = String::new();
    let mut cols = 0;
    for ch in s.chars() {
        let ch = if ch == '\t' { ' ' } else { ch };
        if ch.is_control() {
            continue;
        }
        let w = ch.width().unwrap_or(0);
        if cols + w > max_cols {
            if max_cols > 1 {
                out.pop();
                out.push('…');
            }
            break;
        }
        cols += w;
        out.push(ch);
    }
    out
}

impl Renderer {
    pub fn tty(&self) -> bool {
        self.tty
    }

    pub fn ghosts_enabled(&self) -> bool {
        self.ghosts
    }

    fn clear_ghost_in(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.ghost_visible {
            queue!(out, MoveToColumn(0), Clear(ClearType::CurrentLine))?;
            self.ghost_visible = false;
        }
        Ok(())
    }

    pub fn clear_ghost(&mut self) {
        if !self.ghost_visible {
            return;
        }
        guarded(|out| self.clear_ghost_in(out));
    }

    pub fn forget_ghost(&mut self) {
        self.ghost_cache = None;
    }

    pub fn print_line(
        &mut self,
        file: FileId,
        display: &str,
        line: &LogLine,
        score: Option<f64>,
        provenance: Provenance,
    ) {
        guarded(|out| {
            self.clear_ghost_in(out)?;
            if self.show_headers && self.last_header != Some(file) {
                if self.printed_anything {
                    writeln!(out)?;
                }
                let header = format!("==> {display} <==");
                if self.color {
                    writeln!(out, "{}", header.bold())?;
                } else {
                    writeln!(out, "{header}")?;
                }
                self.last_header = Some(file);
            }
            if provenance == Provenance::Pipeline && self.provenance_markers {
                if self.color {
                    write!(out, "{}", "≈ ".dimmed())?;
                } else {
                    write!(out, "≈ ")?;
                }
            }
            out.write_all(line.raw())?;
            if let (true, true, Some(s)) = (self.tty, self.score, score) {
                let pct = (s * 100.0).round() as u32;
                let tag = format!("  ‹{} {pct}%›", if pct >= 95 { "✓" } else { "~" });
                if self.color {
                    match pct {
                        90.. => write!(out, "{}", tag.green().dimmed())?,
                        60..=89 => write!(out, "{}", tag.yellow().dimmed())?,
                        _ => write!(out, "{}", tag.red().dimmed())?,
                    }
                } else {
                    write!(out, "{tag}")?;
                }
            }
            if line.terminated() || self.ghosts {
                writeln!(out)?;
            }
            self.printed_anything = true;
            self.ghost_cache = None;
            Ok(())
        });
    }

    pub fn show_ghost(&mut self, p: &Prediction) {
        if !self.ghosts {
            return;
        }
        let width = term_width();
        let tag = if p.label.ends_with('…') {
            format!("  ‹🔮 {}›", p.label)
        } else {
            format!("  ‹🔮 {}% {}›", p.confidence.percent(), p.label)
        };
        let tag_cols: usize = tag.chars().map(|c| c.width().unwrap_or(0)).sum();
        let budget = width.saturating_sub(tag_cols + 1).max(8);
        let text = sanitize_for_ghost(&p.text, budget);
        let rendered = if self.color {
            format!("{}{}", text.dimmed().italic(), tag.dimmed())
        } else {
            format!("{text}{tag}")
        };
        self.ghost_cache = Some(rendered);
        self.redraw_ghost();
    }

    fn redraw_ghost(&mut self) {
        let Some(g) = self.ghost_cache.clone() else { return };
        guarded(|out| {
            queue!(out, MoveToColumn(0), Clear(ClearType::CurrentLine))?;
            write!(out, "{g}")?;
            self.ghost_visible = true;
            Ok(())
        });
    }

    /// Leave the ghost on screen for good (non-follow mode exit).
    pub fn persist_ghost(&mut self) {
        if self.ghost_visible {
            guarded(|out| writeln!(out));
            self.ghost_visible = false;
        }
    }

    pub fn notice(&mut self, message: &str) {
        self.clear_ghost();
        eprintln!("tailf-r: {message}");
        if self.ghost_cache.is_some() {
            self.redraw_ghost();
        }
    }
}
