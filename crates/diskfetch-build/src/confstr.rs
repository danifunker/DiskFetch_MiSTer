//! Reads a core's menu definition, its `CONF_STR`, out of its Verilog source.
use diskfetch_core::db::{Kind, Slot};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuOption {
    pub name: String,
    pub values: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Menu {
    /// Empty if the source doesn't spell it out.
    pub core_name: String,
    pub slots: BTreeMap<String, Slot>,
    pub options: Vec<MenuOption>,
    /// Slots whose purpose isn't clear from their text.
    pub unclear: Vec<String>,
}

/// Macros a Quartus project defines.
pub fn macros(qsf: &str) -> HashSet<String> {
    qsf.lines()
        .filter_map(|l| {
            let l = l.trim().strip_prefix("set_global_assignment")?.trim().strip_prefix("-name")?.trim();
            let v = l.strip_prefix("VERILOG_MACRO")?.trim().trim_start_matches('"');
            Some(v.split(['=', '"', ' ']).next()?.to_string())
        })
        .collect()
}

pub fn read(verilog: &str, macros: &HashSet<String>) -> Option<Menu> {
    let text = conf_str(&preprocess(&without_comments(verilog), macros.clone()))?;
    let mut items = text.split(';').peekable();
    // Some cores put their name in a constant, and then the text starts with a menu item.
    let named = items.peek().is_some_and(|n| !n.trim().is_empty() && !n.contains(','));
    let core_name = if named { items.next()?.trim().to_string() } else { String::new() };
    let mut menu = Menu { core_name, ..Menu::default() };
    let mut found: Vec<(u8, bool, Vec<String>, String)> = Vec::new();
    for item in items {
        let item = without_prefix(item);
        let mut fields = item.split(',').map(str::trim);
        let head = fields.next().unwrap_or("");
        if let Some((index, remembered)) = slot_head(head) {
            let ext = item.split(',').nth(1).unwrap_or("");
            let ext = ext.as_bytes().chunks(3).map(|c| String::from_utf8_lossy(c).trim().to_lowercase()).filter(|e| !e.is_empty());
            found.push((index, remembered, ext.collect(), fields.nth(1).unwrap_or("").to_string()));
        } else if head.starts_with(['O', 'o']) && head.len() > 1 {
            if let Some(name) = fields.next().filter(|n| !n.is_empty()) {
                menu.options.push(MenuOption { name: name.into(), values: fields.map(String::from).collect() });
            }
        }
    }
    found.sort();
    found.dedup_by_key(|f| f.0);
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, remembered, ext, label) in found {
        let Some(kind) = kind(&label, &ext) else {
            menu.unclear.push(format!("{index}: {label} [{}]", ext.join(" ")));
            continue;
        };
        let base = match kind {
            Kind::Hdd => "disk",
            Kind::Cdrom => "cdrom",
            Kind::Floppy => "floppy",
            Kind::Tape => "tape",
            Kind::Mo => "mo",
            Kind::Nvram => "nvram",
        };
        let n = count.entry(base).or_default();
        // There's normally one CD drive and one NVRAM, so the first has no number.
        let name = if matches!(kind, Kind::Cdrom | Kind::Nvram) && *n == 0 { base.to_string() } else { format!("{base}{n}") };
        *n += 1;
        menu.slots.insert(name, Slot { index, kind, ext, remembered });
    }
    Some(menu)
}

fn kind(label: &str, ext: &[String]) -> Option<Kind> {
    let l = label.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| l.contains(w));
    let takes = |list: &[&str]| ext.iter().any(|e| list.contains(&e.as_str()));
    Some(if has(&["nvram", "pram", "eeprom"]) || takes(&["nvr", "eep"]) {
        Kind::Nvram
    } else if has(&["cd-rom", "cdrom"]) {
        Kind::Cdrom
    } else if has(&["magneto"]) {
        Kind::Mo
    } else if has(&["tape", "cassette"]) || takes(&["qic"]) {
        Kind::Tape
    } else if has(&["floppy", "fdd"]) {
        Kind::Floppy
    } else if has(&["scsi", "sasi", "hdd", "hard disk", "ide ", "pri. disk", "profile"]) || takes(&["hda", "hdv", "hdf"]) {
        Kind::Hdd
    } else if takes(&["dsk", "adf", "d64", "d88", "fdi", "trd"]) && !takes(&["vhd"]) {
        Kind::Floppy
    } else {
        return None;
    })
}

fn slot_head(head: &str) -> Option<(u8, bool)> {
    let rest = head.strip_prefix('S')?;
    let (rest, remembered) = rest.strip_prefix('C').map_or((rest, false), |r| (r, true));
    let mut c = rest.chars();
    let index = c.next()?.to_digit(10)? as u8;
    c.next().is_none().then_some((index, remembered))
}

/// Drops what hides or disables an item (`h0`, `D1`) and the page it's on (`P2`).
fn without_prefix(item: &str) -> &str {
    let mut s = item.trim();
    loop {
        let b = s.as_bytes();
        let conditional = b.len() > 2 && matches!(b[0], b'H' | b'h' | b'D' | b'd') && b[1].is_ascii_alphanumeric();
        let page = b.len() > 2 && b[0] == b'P' && b[1].is_ascii_digit() && b[2] != b',';
        if !conditional && !page || !s.is_char_boundary(2) || s.starts_with("DIP") {
            return s;
        }
        s = &s[2..];
    }
}

fn without_comments(t: &str) -> String {
    let (b, mut out, mut i) = (t.as_bytes(), Vec::with_capacity(t.len()), 0);
    while i < b.len() {
        if b[i] == b'"' {
            let end = string_end(b, i);
            out.extend_from_slice(&b[i..end]);
            i = end;
        } else if b[i..].starts_with(b"//") {
            i += b[i..].iter().position(|c| *c == b'\n').unwrap_or(b.len() - i);
        } else if b[i..].starts_with(b"/*") {
            i += b[i..].windows(2).position(|w| w == b"*/").map_or(b.len() - i, |p| p + 2);
            out.push(b' ');
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Just past the closing quote of the string starting at `i`; a string never spans lines.
fn string_end(b: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < b.len() && b[j] != b'"' && b[j] != b'\n' {
        j += if b[j] == b'\\' { 2 } else { 1 };
    }
    (j + 1).min(b.len())
}

fn preprocess(t: &str, mut macros: HashSet<String>) -> String {
    // Conditions can be written inside a line; give each its own.
    let t = ["`ifdef", "`ifndef", "`elsif", "`else", "`endif"].iter().fold(t.to_string(), |t, d| t.replace(d, &format!("\n{d}")));
    let mut out = String::new();
    // Whether this branch is on, and whether any branch so far was.
    let mut stack: Vec<(bool, bool)> = Vec::new();
    for line in t.lines() {
        let on = stack.iter().all(|s| s.0);
        let mut words = line.split_whitespace();
        let (word, name) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        match word {
            "`ifdef" | "`ifndef" => {
                let yes = macros.contains(name) == (word == "`ifdef");
                stack.push((yes, yes));
            }
            "`elsif" | "`else" => {
                if let Some(s) = stack.last_mut() {
                    let yes = !s.1 && (word == "`else" || macros.contains(name));
                    *s = (yes, s.1 || yes);
                }
            }
            "`endif" => {
                stack.pop();
            }
            "`define" if on => {
                macros.insert(name.to_string());
            }
            "`undef" if on => {
                macros.remove(name);
            }
            _ if on => {
                out.push_str(line);
                out.push('\n');
            }
            _ => {}
        }
        // What follows a condition on the same line belongs to the branch it opens.
        let named = matches!(word, "`ifdef" | "`ifndef" | "`elsif");
        if (named || matches!(word, "`else" | "`endif")) && stack.iter().all(|s| s.0) {
            let used = if named { line.find(name).map_or(line.len(), |i| i + name.len()) } else { line.find(word).unwrap_or(0) + word.len() };
            out.push_str(&line[used.min(line.len())..]);
            out.push('\n');
        }
    }
    out
}

/// The strings that make up the `CONF_STR` parameter, joined.
fn conf_str(t: &str) -> Option<String> {
    let mut from = 0;
    let at = loop {
        let i = from + t[from..].find("CONF_STR")?;
        let rest = t[i + 8..].trim_start_matches(|c: char| c.is_alphanumeric() || c == '_').trim_start();
        if let Some(r) = rest.strip_prefix('=').filter(|r| !r.starts_with('=')) {
            break t.len() - r.len();
        }
        from = i + 8;
    };
    let (b, mut i, mut depth, mut out) = (t.as_bytes(), at, 0, Vec::new());
    while i < b.len() {
        match b[i] {
            b'"' => {
                let end = string_end(b, i);
                out.extend_from_slice(&b[i + 1..end - 1]);
                i = end;
                continue;
            }
            b'{' => depth += 1,
            b'}' => depth -= 1,
            b';' if depth <= 0 => break,
            _ => {}
        }
        i += 1;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORE: &str = r#"
module emu; // "CONF_STR = no"
`ifdef MACIICX
  `define CX
`endif
localparam CONF_STR = {
    `ifdef NOPE "not here" `else "" `endif
`ifdef CX
	"MACIICX;;",
`else
	"MACSE30;;",
`endif
	"-;",
	"SC2,IMGVHDHDA,Mount SCSI-0;", /* "S9,XXX,No;" */
	"D0SC3,IMGVHDHDA,Mount SCSI-1;",
	"SC4,ISOTO*,Mount CD-ROM;",
	"S0,DSKIM*DC*MO*,Mount Internal Floppy;",
	"P1,Audio & Video;",
	"P2SC5,NVR,Mount PRAM;",
	"S6,XYZ,Mystery;",
	"h1O[11:10],Memory,8 MB,16 MB;",
	"V,v",`BUILD_DATE
};
wire x = CONF_STR;
"#;

    #[test]
    fn reads_slots_and_options() {
        let m = read(CORE, &macros("set_global_assignment -name VERILOG_MACRO \"MACIICX=1\"\n")).unwrap();
        assert_eq!(m.core_name, "MACIICX");
        let got: Vec<_> = m.slots.iter().map(|(n, s)| (n.as_str(), s.index, s.remembered)).collect();
        assert_eq!(got, [("cdrom", 4, true), ("disk0", 2, true), ("disk1", 3, true), ("floppy0", 0, false), ("nvram", 5, true)]);
        assert_eq!(m.slots["floppy0"].ext, ["dsk", "im*", "dc*", "mo*"]);
        assert_eq!(m.unclear, ["6: Mystery [xyz]"]);
        assert_eq!(m.options, [MenuOption { name: "Memory".into(), values: vec!["8 MB".into(), "16 MB".into()] }]);
        assert_eq!(read(CORE, &HashSet::new()).unwrap().core_name, "MACSE30");
        let unnamed = read(r#"parameter CONF_STR = {NAME, "S0,IMG,Hard Disk 1;"};"#, &HashSet::new()).unwrap();
        assert!(unnamed.core_name.is_empty() && unnamed.slots.contains_key("disk0"));
        assert!(read("module x; endmodule", &HashSet::new()).is_none());
    }
}
