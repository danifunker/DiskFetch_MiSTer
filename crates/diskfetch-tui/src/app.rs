//! Menu state and key handling. Drawing is in `ui.rs`; nothing here touches the terminal.
use anyhow::Result;
use diskfetch_core::db::{Core, Db, Package};
use diskfetch_core::http::Agent;
use diskfetch_core::install::{self, Plan, Space};
use diskfetch_core::progress::{human, Progress, RateMeter};
use diskfetch_core::state::{Install, State};
use diskfetch_core::storage::{free_space, Storage};
use diskfetch_core::{launch, mount, names, resize, speed, Cancelled};
use ratatui::crossterm::event::KeyCode;
use std::sync::{mpsc, Arc};
use std::time::Instant;

/// The on-screen keyboard, for people with only a controller.
pub const KEYS: [&str; 4] = ["1234567890", "abcdefghij", "klmnopqrst", "uvwxyz-_()"];
pub const KEY_ACTIONS: [&str; 4] = ["Shift", "Space", "Delete", "Done"];

#[derive(Clone)]
pub struct Request {
    pub core: String,
    pub package: String,
    pub drive: usize,
    pub name: Option<String>,
    pub size: Option<u64>,
    /// Asked for as a secondary copy, so it needs a name of its own.
    pub copy: bool,
}

#[derive(Clone)]
pub enum Action {
    Download(Request),
    Reset(Install),
    Remove(Install),
    Mount(Install),
}

pub struct Keyboard {
    pub text: String,
    pub row: usize,
    pub col: usize,
    pub shift: bool,
    pub error: Option<String>,
}

pub enum Screen {
    Cores { sel: usize },
    Packages { core: String, sel: usize },
    Package { core: String, package: String, sel: usize },
    Copy { install: Install, sel: usize },
    Drives { req: Request, sel: usize },
    Name { req: Request, kb: Keyboard },
    Size { req: Request, sel: usize },
    Confirm { title: String, lines: Vec<String>, yes: String, no: String, sel: usize, action: Action },
    Working,
    Message { title: String, lines: Vec<String> },
}

pub struct Job {
    pub title: String,
    pub progress: Arc<Progress>,
    pub meter: RateMeter,
    result: mpsc::Receiver<Result<Install>>,
}

pub struct App {
    pub db: Db,
    pub storage: Storage,
    pub state: State,
    pub note: Option<String>,
    pub show_all: bool,
    pub stack: Vec<Screen>,
    pub job: Option<Job>,
    pub quit: bool,
    agent: Agent,
}

impl App {
    pub fn new(db: Db, storage: Storage, agent: Agent, note: Option<String>) -> Result<App> {
        let trouble = launch::sync(&storage, &db);
        let state = State::load(&storage)?;
        let note = note.into_iter().chain(trouble).reduce(|a, b| format!("{a}. {b}"));
        Ok(App { db, storage, state, note, show_all: false, stack: vec![Screen::Cores { sel: 0 }], job: None, quit: false, agent })
    }

    /// Cores to list with their download counts: those with downloads first.
    pub fn cores(&self) -> Vec<(&Core, usize)> {
        let mut v: Vec<_> = self
            .db
            .cores
            .iter()
            .map(|c| (c, self.db.packages_for(&c.folder).count()))
            .filter(|(_, n)| self.show_all || *n > 0)
            .collect();
        v.sort_by_key(|(_, n)| *n == 0);
        v
    }

    pub fn core(&self, folder: &str) -> &Core {
        self.db.core(folder).expect("screens only hold cores from the database")
    }

    pub fn package(&self, id: &str) -> &Package {
        self.db.package(id).expect("screens only hold packages from the database")
    }

    pub fn copies(&self, core: &str, package: &str) -> Vec<&Install> {
        self.state.installs.iter().filter(|i| i.package == package && i.core == core && i.present()).collect()
    }

    /// Rows on a package's screen: its copies, then the download action.
    pub fn package_rows(&self, core: &str, package: &str) -> Vec<String> {
        let copies = self.copies(core, package);
        let mut rows: Vec<String> = copies.iter().map(|i| i.title().to_string()).collect();
        rows.push(if copies.is_empty() { "Download" } else { "Download secondary copy" }.into());
        rows
    }

    /// Whether this copy is what the core loads at start.
    pub fn is_mounted(&self, i: &Install) -> bool {
        let Some(f) = i.files.first() else { return false };
        let ours = self.storage.main_path(&i.dir.join(&f.name));
        ours.is_some() && mount::current(&self.storage, self.core(&i.core), &f.slot) == ours
    }

    pub fn tick(&mut self) {
        let Some(job) = &mut self.job else { return };
        let (phase, label, done, _) = job.progress.snapshot();
        job.meter.update(Instant::now(), phase, &label, done);
        let result = match job.result.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("The download stopped unexpectedly")),
        };
        self.job = None;
        self.back_to_package();
        self.reload();
        match result {
            Ok(install) if self.offer_launcher(&install) => {}
            Ok(install) => self.push(Screen::Confirm {
                title: "Installed".into(),
                lines: vec![install.title().into(), String::new(), "Load it the next time the core starts?".into()],
                yes: "Yes, load it".into(),
                no: "Not now".into(),
                sel: 0,
                action: Action::Mount(install),
            }),
            Err(e) if e.is::<Cancelled>() => {
                self.message("Stopped", vec!["Start it again to continue where it stopped.".into()])
            }
            Err(e) => self.error(e),
        }
    }

    /// Adds the disk to the MiSTer menu and says where. False if it has no launcher.
    fn offer_launcher(&mut self, install: &Install) -> bool {
        let made = launch::add(&self.storage, self.core(&install.core), self.package(&install.package), install);
        self.reload();
        match made {
            Ok(None) => false,
            Ok(Some(l)) => {
                let lines = vec![
                    install.title().into(),
                    String::new(),
                    "Start it from the MiSTer menu:".into(),
                    launch::menu_path(&l),
                ];
                self.message("Installed", lines);
                true
            }
            Err(e) => {
                let mut lines = vec!["The disk is installed, but couldn't be added to the MiSTer menu:".to_string()];
                lines.extend(e.chain().map(|c| c.to_string()));
                self.message("Installed", lines);
                true
            }
        }
    }

    fn reload(&mut self) {
        match State::load(&self.storage) {
            Ok(s) => self.state = s,
            Err(e) => self.error(e),
        }
    }

    fn push(&mut self, s: Screen) {
        self.stack.push(s);
    }

    fn message(&mut self, title: &str, lines: Vec<String>) {
        self.push(Screen::Message { title: title.into(), lines });
    }

    fn error(&mut self, e: anyhow::Error) {
        self.message("That didn't work", e.chain().map(|c| c.to_string()).collect());
    }

    fn back_to_package(&mut self) {
        while self.stack.len() > 1 && !matches!(self.stack.last(), Some(Screen::Package { .. })) {
            self.stack.pop();
        }
        if let Some(Screen::Package { sel, .. }) = self.stack.last_mut() {
            *sel = 0;
        }
    }

    pub fn key(&mut self, k: KeyCode) {
        if let Some(job) = &self.job {
            if k == KeyCode::Esc {
                job.progress.cancel();
            }
            return;
        }
        if let Some(Screen::Name { .. }) = self.stack.last() {
            return self.name_key(k);
        }
        match k {
            KeyCode::Esc | KeyCode::Backspace => self.back(),
            KeyCode::Enter => self.enter(),
            KeyCode::Up | KeyCode::Left => self.step(-1),
            KeyCode::Down | KeyCode::Right => self.step(1),
            KeyCode::PageUp => self.step(-10),
            KeyCode::PageDown => self.step(10),
            KeyCode::Char('q') if self.stack.len() == 1 => self.quit = true,
            KeyCode::Tab | KeyCode::Char('a') if self.stack.len() == 1 => self.toggle_all(),
            _ => {}
        }
    }

    fn toggle_all(&mut self) {
        self.show_all = !self.show_all;
        if let Some(Screen::Cores { sel }) = self.stack.last_mut() {
            *sel = 0;
        }
    }

    fn back(&mut self) {
        if self.stack.len() > 1 {
            self.stack.pop();
        } else {
            self.quit = true;
        }
    }

    fn rows(&self) -> usize {
        match self.stack.last() {
            // One extra row switches between the short and full lists.
            Some(Screen::Cores { .. }) => self.cores().len() + 1,
            Some(Screen::Packages { core, .. }) => self.db.packages_for(core).count(),
            Some(Screen::Package { core, package, .. }) => self.package_rows(core, package).len(),
            Some(Screen::Copy { .. }) => 3,
            Some(Screen::Drives { .. }) => self.storage.drives.len(),
            Some(Screen::Size { req, .. }) => self.sizes(req).len(),
            Some(Screen::Confirm { .. }) => 2,
            _ => 0,
        }
    }

    fn step(&mut self, by: isize) {
        let n = self.rows();
        if let Some(
            Screen::Cores { sel }
            | Screen::Packages { sel, .. }
            | Screen::Package { sel, .. }
            | Screen::Copy { sel, .. }
            | Screen::Drives { sel, .. }
            | Screen::Size { sel, .. }
            | Screen::Confirm { sel, .. },
        ) = self.stack.last_mut()
        {
            let n = n as isize;
            if n == 0 {
                return;
            }
            let at = *sel as isize + by;
            // Single steps wrap round; page jumps stop at the ends.
            *sel = if by.abs() == 1 { at.rem_euclid(n) } else { at.clamp(0, n - 1) } as usize;
        }
    }

    fn enter(&mut self) {
        match self.stack.last() {
            Some(Screen::Cores { sel }) => {
                let cores = self.cores();
                match cores.get(*sel) {
                    None => self.toggle_all(),
                    Some((c, 0)) => {
                        let name = c.name.clone();
                        self.message("Nothing here yet", vec![format!("There are no downloads for {name} yet.")]);
                    }
                    Some((c, _)) => {
                        let core = c.folder.clone();
                        self.push(Screen::Packages { core, sel: 0 });
                    }
                }
            }
            Some(Screen::Packages { core, sel }) => {
                let id = self.db.packages_for(core).nth(*sel).map(|p| p.id.clone());
                if let Some(package) = id {
                    let core = core.clone();
                    self.push(Screen::Package { core, package, sel: 0 });
                }
            }
            Some(Screen::Package { core, package, sel }) => {
                let copies = self.copies(core, package);
                if let Some(i) = copies.get(*sel) {
                    let install = (*i).clone();
                    return self.push(Screen::Copy { install, sel: 0 });
                }
                // Default to wherever the core looks now, so nothing moves by accident.
                let drive = self.storage.home(self.core(core).core_name()).map_or(self.storage.drives.len() - 1, |h| h.drive);
                let req = Request { core: core.clone(), package: package.clone(), drive, name: None, size: None, copy: !copies.is_empty() };
                if self.storage.drives.len() > 1 {
                    self.push(Screen::Drives { req, sel: drive });
                } else {
                    self.drive_chosen(req);
                }
            }
            Some(Screen::Copy { install, sel }) => {
                let (install, sel) = (install.clone(), *sel);
                self.copy_action(install, sel);
            }
            Some(Screen::Drives { req, sel }) => {
                let mut req = req.clone();
                req.drive = *sel;
                self.drive_chosen(req);
            }
            Some(Screen::Size { req, sel }) => {
                let mut req = req.clone();
                req.size = self.sizes(&req)[*sel];
                self.confirm_download(req);
            }
            Some(Screen::Confirm { sel, action, .. }) => {
                let (yes, action) = (*sel == 0, action.clone());
                self.stack.pop();
                if yes {
                    self.perform(action);
                }
            }
            Some(Screen::Message { .. }) => self.back(),
            _ => {}
        }
    }

    fn drive_chosen(&mut self, req: Request) {
        let dir = self.storage.target(req.drive, self.core(&req.core).core_name());
        let core = self.core(&req.core);
        let package = self.package(&req.package);
        let taken = install::published_names(core, package).iter().any(|n| names::exists(&dir, n));
        if req.copy || taken {
            let error = (!req.copy).then(|| "A file with that name is already there. It won't be replaced.".to_string());
            let text = install::suggest_name(core, package, &dir);
            // Start on Done: with a real keyboard you can just type and press Enter.
            let kb = Keyboard { text, row: KEYS.len(), col: 3, shift: false, error };
            self.push(Screen::Name { req, kb });
        } else {
            self.choose_size(req);
        }
    }

    /// Sizes on offer; the first is the disk as published.
    pub fn sizes(&self, req: &Request) -> Vec<Option<u64>> {
        let more = self.package(&req.package).resize.iter().flat_map(|r| &r.sizes);
        std::iter::once(None).chain(more.copied().map(Some)).collect()
    }

    fn choose_size(&mut self, req: Request) {
        if self.sizes(&req).len() > 1 {
            self.push(Screen::Size { req, sel: 0 });
        } else {
            self.confirm_download(req);
        }
    }

    fn confirm_download(&mut self, req: Request) {
        let core = self.core(&req.core);
        let package = self.package(&req.package);
        let made = Plan::new(core, package, &self.storage, req.drive, req.name.as_deref())
            .and_then(|p| p.with_size(package, req.size))
            .and_then(|p| Ok((p.space()?, p)));
        let (space, plan) = match made {
            Ok(x) => x,
            Err(e) => return self.error(e),
        };
        let drive = &self.storage.drives[req.drive].label;
        let mut lines: Vec<String> = plan.files.iter().map(|f| f.name.clone()).collect();
        lines.extend([String::new(), format!("Save to:    {drive}")]);
        lines.extend(req.size.map(|s| format!("Disk size:  {}", resize::label(s))));
        lines.extend(space_lines(&space));
        lines.extend(self.time_line(&space, &plan.dir));
        if !space.fits() {
            lines.extend([String::new(), format!("Free up {} and try again.", human(space.peak - space.free))]);
            return self.message("Not enough space", lines);
        }
        let roms = self.storage.hidden_by_move(core.core_name(), req.drive).len();
        let moves = self.storage.home(core.core_name()).is_some_and(|h| req.drive < h.drive);
        if moves {
            lines.extend([String::new(), format!("{} will use this drive from now on.", core.name)]);
            if roms > 0 {
                lines.push(format!("Its {roms} ROM file(s) will be copied here too."));
            }
        }
        self.push(Screen::Confirm {
            title: "Download this?".into(),
            lines,
            yes: "Download".into(),
            no: "Cancel".into(),
            sel: 0,
            action: Action::Download(req),
        });
    }

    fn time_line(&self, space: &Space, dir: &std::path::Path) -> Option<String> {
        let rate = speed::expected(&self.storage, dir)?;
        Some(format!("Takes:      {}, if the download keeps up", speed::about(space.written, rate)))
    }

    fn copy_action(&mut self, install: Install, sel: usize) {
        match sel {
            0 => self.perform(Action::Mount(install)),
            1 => {
                let made = Plan::reset(self.core(&install.core), self.package(&install.package), &self.storage, &install)
                    .and_then(|p| Ok((p.space()?, p.dir)));
                let (space, dir) = match made {
                    Ok(x) => x,
                    Err(e) => return self.error(e),
                };
                let mut lines = vec![install.title().to_string(), String::new()];
                lines.extend(space_lines(&space));
                lines.extend(self.time_line(&space, &dir));
                if !space.fits() {
                    return self.message("Not enough space", lines);
                }
                lines.extend([String::new(), "Everything you saved on this copy will be lost.".into()]);
                self.push(Screen::Confirm {
                    title: "Reset to original?".into(),
                    lines,
                    yes: "Reset it".into(),
                    no: "Keep it".into(),
                    sel: 1,
                    action: Action::Reset(install),
                });
            }
            _ => {
                let mut lines: Vec<String> = install.files.iter().map(|f| f.name.clone()).collect();
                lines.extend([String::new(), "These files will be deleted, with everything saved on them.".into()]);
                self.push(Screen::Confirm {
                    title: "Remove this copy?".into(),
                    lines,
                    yes: "Remove it".into(),
                    no: "Keep it".into(),
                    sel: 1,
                    action: Action::Remove(install),
                });
            }
        }
    }

    fn perform(&mut self, action: Action) {
        match action {
            Action::Download(req) => {
                let core = self.core(&req.core);
                let hidden = self.storage.hidden_by_move(core.core_name(), req.drive);
                let dir = self.storage.target(req.drive, core.core_name());
                let package = self.package(&req.package);
                let plan = Plan::new(core, package, &self.storage, req.drive, req.name.as_deref())
                    .and_then(|p| p.with_size(package, req.size));
                match plan {
                    Ok(p) => self.start(p, hidden, dir),
                    Err(e) => self.error(e),
                }
            }
            Action::Reset(i) => {
                match Plan::reset(self.core(&i.core), self.package(&i.package), &self.storage, &i) {
                    Ok(p) => self.start(p, vec![], i.dir),
                    Err(e) => self.error(e),
                }
            }
            Action::Remove(i) => {
                let r = install::remove(&self.storage, self.core(&i.core), &i);
                self.back_to_package();
                self.reload();
                if let Err(e) = r {
                    self.error(e);
                }
            }
            Action::Mount(i) => match mount::mount(&self.storage, self.core(&i.core), &i) {
                Ok(m) => {
                    let mut lines = Vec::new();
                    if !m.mounted.is_empty() {
                        lines.push("Loads the next time the core starts:".into());
                        lines.extend(m.mounted);
                    }
                    if !m.manual.is_empty() {
                        lines.push("Pick this in the core's own menu:".into());
                        lines.extend(m.manual);
                    }
                    self.message("Ready", lines);
                }
                Err(e) => self.error(e),
            },
        }
    }

    fn start(&mut self, plan: Plan, roms: Vec<std::path::PathBuf>, dir: std::path::PathBuf) {
        let title = plan.files.first().map(|f| f.name.clone()).unwrap_or_default();
        let progress = Arc::new(Progress::default());
        let (tx, result) = mpsc::channel();
        let (storage, agent, p) = (self.storage.clone(), self.agent.clone(), progress.clone());
        std::thread::spawn(move || {
            // ROMs go first: once the folder exists, the core looks there.
            let r = install::copy_hidden(&roms, &dir).and_then(|_| plan.run(&storage, &agent, &p));
            let _ = tx.send(r);
        });
        self.job = Some(Job { title, progress, meter: RateMeter::default(), result });
        self.push(Screen::Working);
    }

    fn name_key(&mut self, k: KeyCode) {
        let Some(Screen::Name { kb, .. }) = self.stack.last_mut() else { return };
        let bottom = KEYS.len();
        let mut typed = None;
        match k {
            KeyCode::Esc => return self.back(),
            KeyCode::Up | KeyCode::Down => {
                let old = kb.row;
                kb.row = if k == KeyCode::Up { (old + bottom) % (bottom + 1) } else { (old + 1) % (bottom + 1) };
                // Four wide keys sit under ten narrow ones.
                if old != bottom && kb.row == bottom {
                    kb.col = kb.col * 4 / 10;
                } else if old == bottom && kb.row != bottom {
                    kb.col = kb.col * 10 / 4;
                }
            }
            KeyCode::Left | KeyCode::Right => {
                let n = if kb.row == bottom { KEY_ACTIONS.len() } else { KEYS[kb.row].len() };
                kb.col = if k == KeyCode::Left { (kb.col + n - 1) % n } else { (kb.col + 1) % n };
            }
            KeyCode::Backspace => {
                kb.text.pop();
                kb.error = None;
            }
            KeyCode::Char(c) => {
                typed = Some(c);
                // Leave the cursor on Done so Enter finishes.
                (kb.row, kb.col) = (bottom, 3);
            }
            KeyCode::Enter if kb.row < bottom => {
                let c = KEYS[kb.row].as_bytes()[kb.col] as char;
                typed = Some(if kb.shift { c.to_ascii_uppercase() } else { c });
            }
            KeyCode::Enter => match kb.col {
                0 => kb.shift = !kb.shift,
                1 => typed = Some(' '),
                2 => {
                    kb.text.pop();
                    kb.error = None;
                }
                _ => return self.name_done(),
            },
            _ => {}
        }
        if let Some(c) = typed {
            if kb.text.len() < names::MAX_LEN - 20 {
                kb.text.push(c);
            }
            kb.error = None;
        }
    }

    fn name_done(&mut self) {
        let Some(Screen::Name { req, kb }) = self.stack.last() else { return };
        let mut req = req.clone();
        let stem = install::typed_stem(self.package(&req.package), &kb.text);
        let checked = names::validate(&stem).and_then(|_| {
            Plan::new(self.core(&req.core), self.package(&req.package), &self.storage, req.drive, Some(&stem)).map(|_| ())
        });
        if let Err(e) = checked {
            if let Some(Screen::Name { kb, .. }) = self.stack.last_mut() {
                kb.error = Some(e.to_string());
            }
            return;
        }
        req.name = Some(stem);
        self.choose_size(req);
    }

    pub fn drive_rows(&self) -> Vec<(String, String)> {
        self.storage
            .drives
            .iter()
            .map(|d| (d.label.clone(), free_space(&d.path).map(|f| format!("{} free", human(f))).unwrap_or("?".into())))
            .collect()
    }
}

fn space_lines(s: &Space) -> Vec<String> {
    vec![
        format!("Download:   {}", human(s.download)),
        format!("On disk:    {}", human(s.installed)),
        format!("Needs free: {} (while unpacking)", human(s.peak)),
        format!("Free now:   {}", human(s.free)),
    ]
}
