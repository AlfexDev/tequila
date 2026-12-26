//! "Report a problem": one zip with everything that helps to find what is wrong, for the player to put into the chat
//! or a GitHub issue. It is made in the launcher's own folder and stays there: nothing is sent.
//!
//! What names the player or the one PC is taken out of every file ([`support::Anonymizer`]), and no save, no memory
//! dump and nothing made from the game's files ever goes in.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::{
    bindings,
    config::Config,
    hardware::Hardware,
    known, native,
    pcinfo::{self, Module, Pc},
    pcsetup, process, saves, screenshots,
    sessions::{self, Session},
    settings::{self, Values},
    support::{self, Anonymizer},
    updater,
};

const FORMAT: u32 = 1;
/// What the player can choose from.
pub const CATEGORIES: [&str; 7] = ["crash", "wont-start", "low-fps", "looks-wrong", "sound", "controls", "other"];
const LONGEST_COMMENT: usize = 4000;
/// Pictures are left out beyond so many bytes, or so many: a chat takes 10 MB.
const PICTURE_BYTES: usize = 7 << 20;
const MOST_PICTURES: usize = 8;
/// A picture of no session in the report still helps if it is this new.
const NEW_PICTURE: u64 = 3 * 24 * 3600;
const MOST_CRASHES: usize = 8;
const STALL_LINES: usize = 300;
const MOST_NATIVE_LOGS: usize = 4;
/// So many reports are kept.
const MOST_REPORTS: usize = 10;
const PREFIX: &str = "tequila-report-";

/// What a report is made from.
pub struct Request<'a> {
    pub base: &'a Path,
    pub hardware: &'a Hardware,
    pub pc: &'a Pc,
    pub launch_env: &'a [(String, String)],
    pub build_id: &'a str,
    pub category: &'a str,
    pub comment: &'a str,
    /// Where to look for the player's pictures, if they are to go with it.
    pub pictures: Option<&'a dyn Fn(&Path, &Values) -> Vec<screenshots::Picture>>,
    /// What PC Setup says.
    pub checks: Vec<pcsetup::Check>,
    pub known: &'a known::List,
    pub anonymizer: &'a Anonymizer,
}

#[derive(Debug, Serialize)]
pub struct Entry {
    name: String,
    size: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub name: String,
    pub size: u64,
    /// Each file in it, with its size.
    pub files: Vec<Entry>,
    pub known: Vec<known::Found>,
    /// When each session began, the newest first (seconds since 1970).
    pub sessions: Vec<Option<u64>>,
    pub pictures: usize,
    /// The short text, for a chat.
    pub summary: String,
}

pub fn folder(base: &Path) -> PathBuf {
    base.join("logs").join("reports")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

fn changed(path: &Path) -> Option<u64> {
    Some(fs::metadata(path).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

fn text_of(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// The strings of `value` without what names the player. (Not its text as a whole: names of fields such as `token`
/// are ours.)
fn clean(value: Value, anonymizer: &Anonymizer) -> Value {
    match value {
        Value::String(text) => anonymizer.clean(&text).into(),
        Value::Array(list) => list.into_iter().map(|value| clean(value, anonymizer)).collect(),
        Value::Object(map) => map.into_iter().map(|(key, value)| (key, clean(value, anonymizer))).collect(),
        other => other,
    }
}

/// Every setting in the player's own file, known to this launcher or not.
fn kept_settings(text: &str) -> Values {
    text.lines().filter_map(settings::entry).map(|(key, value)| (key.to_owned(), value.to_owned())).collect()
}

/// What the native game wrote beside `launcher.log`: of a game that was started without the launcher, or that went on
/// after the launcher was closed, only its own log tells.
fn add_native(sessions: &mut Vec<Session>, logs: &[PathBuf]) {
    for path in logs {
        let Some(text) = text_of(path) else { continue };
        let own = Session { play: true, text, ..Session::default() };
        let (Some(started), Some(ended)) = (own.started(), own.ended()) else { continue };
        if !own.text.contains(" tequila_pc::") {
            continue;
        }
        match sessions.iter_mut().find(|session| session.play && session.holds(started)) {
            Some(session) => {
                let there = session.ended().unwrap_or(ended);
                if session.end() == sessions::End::Running && ended > there {
                    let more: Vec<&str> = own.text.lines().skip_while(|line| sessions::time_in(line).is_none_or(|time| time <= there)).collect();
                    session.text += &format!("{}after the launcher was closed\n{}\n", sessions::OURS, more.join("\n"));
                }
            }
            None => sessions.push(own),
        }
    }
    // (A start without any time in it is the newest, if it is the first.)
    if sessions.first().is_some_and(|newest| newest.started().is_some()) {
        sessions.sort_by_key(|session| std::cmp::Reverse(session.started()));
    }
    sessions.truncate(sessions::MOST + 1);
}

/// What is known of `session`: its log first, and what the launcher sees now where that was the same then.
fn facts(session: &Session, newest: bool, request: &Request, config: Option<&Config>, kept: &(Values, Option<u64>)) -> BTreeMap<&'static str, Value> {
    let mut facts = session.facts();
    let pc = request.pc;
    let mut put = |key: &'static str, value: Option<Value>| {
        if let Some(value) = value {
            facts.entry(key).or_insert(value);
        }
    };
    put("linux", Some(pc.wine.is_some().into()));
    if newest {
        put("gpu", pc.gpu.clone().map(Into::into));
        put("vram_mib", pc.vram_mib.map(Into::into));
        put("driver", pc.driver.as_deref().and_then(|driver| driver.parse::<f64>().ok()).map(Into::into));
        put("windows_build", pc.windows_build.map(Into::into));
        put("ram_gib", pc.ram_mib.map(|ram| ((ram as f64 / 102.4).round() / 10.0).into()));
        if session.build().is_some_and(|build| build == request.build_id) {
            put("version", Some(updater::CURRENT_VERSION.into()));
        }
    }
    // A setting that was changed since, or that a check held at another value, says nothing of that session.
    let ended = session.ended();
    let still = |changed: Option<u64>| changed.is_some_and(|changed| newest && ended.is_none_or(|ended| changed <= ended + 5));
    if session.check_step().is_none() {
        if still(kept.1) {
            for (key, value) in sessions::setting_facts(kept.0.iter().map(|(key, value)| (key.as_str(), value.as_str()))) {
                put(key, Some(value));
            }
        }
        if still(changed(&request.base.join("launcher-config.json"))) {
            put("profile", config.map(|config| config.launch.console.clone().into()));
        }
    }
    facts
}

/// The mods of both kinds of folder, and the files that Windows loads in place of its own.
fn modules(config: &Config) -> (Vec<Module>, Vec<Module>) {
    let Some(root) = config.paths.larp_exe.parent().filter(|root| root.is_absolute()) else { return Default::default() };
    let folder = root.join("mods");
    let off = larp_modman::is_all_off(&folder) || larp_modman::env_off();
    let mut mods: Vec<Module> = larp_modman::list(&folder)
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| pcinfo::module(&entry.path, "mods", entry.enabled && !off))
        .collect();
    let native = root.join(native::FOLDER);
    let is_mod = |name: &str| name.to_ascii_lowercase().ends_with(".asi");
    let mut proxies = Vec::new();
    for (folder, place) in [(root, "beside tequila.exe"), (native.as_path(), "native")] {
        mods.extend(pcinfo::files(folder, is_mod).iter().filter_map(|path| pcinfo::module(path, place, true)));
        proxies.extend(pcinfo::files(folder, pcinfo::is_proxy).iter().filter_map(|path| pcinfo::module(path, place, true)));
        for (inner, ends) in [("plugins", [".dll", ".asi"]), ("scripts", [".dll", ".lua"])] {
            let taken = |name: &str| ends.iter().any(|end| name.to_ascii_lowercase().ends_with(end));
            let place = if place == "native" { format!("native\\{inner}") } else { inner.to_owned() };
            mods.extend(pcinfo::files(&folder.join(inner), taken).iter().filter_map(|path| pcinfo::module(path, &place, true)));
        }
    }
    (mods, proxies)
}

struct Files {
    list: Vec<(String, Vec<u8>)>,
}

impl Files {
    /// A text, without what names the player.
    fn text(&mut self, name: impl Into<String>, text: &str, anonymizer: &Anonymizer) {
        if !text.trim().is_empty() {
            self.list.push((name.into(), (anonymizer.clean(text) + "\n").into_bytes()));
        }
    }

    fn zip(&self, to: &Path) -> Result<()> {
        let part = to.with_extension("part");
        let write = || {
            let mut zip = zip::ZipWriter::new(fs::File::create(&part)?);
            let options = zip::write::SimpleFileOptions::default().large_file(false);
            for (name, bytes) in &self.list {
                // (A JPEG gets no smaller.)
                let method = if name.ends_with(".jpg") { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated };
                zip.start_file(name, options.compression_method(method))?;
                zip.write_all(bytes)?;
            }
            zip.finish()?.sync_all()?;
            fs::rename(&part, to)?;
            Result::<()>::Ok(())
        };
        write().inspect_err(|_| _ = fs::remove_file(&part)).context("Writing the report")
    }
}

/// Lets go of the oldest reports.
fn tidy(folder: &Path) {
    let mut old = pcinfo::files(folder, is_report);
    old.truncate(old.len().saturating_sub(MOST_REPORTS));
    for path in old {
        let _ = fs::remove_file(path);
    }
}

fn is_report(name: &str) -> bool {
    name.strip_prefix(PREFIX).and_then(|rest| rest.strip_suffix(".zip")).is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
}

/// The report `name` in the launcher's folder, for showing it.
pub fn path_of(base: &Path, name: &str) -> Result<PathBuf> {
    ensure!(is_report(name), "This is no report");
    let path = folder(base).join(name);
    ensure!(path.is_file(), "The report is no longer there");
    Ok(path)
}

pub fn make(request: &Request) -> Result<Report> {
    ensure!(CATEGORIES.contains(&request.category), "Unknown kind of problem");
    let comment: String = request.comment.trim().chars().take(LONGEST_COMMENT).collect();
    let anonymizer = request.anonymizer;
    let logs = request.base.join("logs");
    let config = request.base.join("launcher-config.json").is_file().then(|| Config::load(request.base).ok()).flatten();
    let data = config.as_ref().map(|config| config.paths.data_dir.clone()).filter(|data| data.is_absolute());
    let title = data.as_ref().map(|data| data.join(saves::TITLE));

    // The sessions, with what lies beside the launcher's log.
    let start_log = std::env::var_os("LARP_LOG_FILE").filter(|v| !v.is_empty()).map_or_else(|| logs.join(native::START_LOG), PathBuf::from);
    let native_logs: Vec<PathBuf> = native::logs(&native::log_beside(&start_log)).into_iter().take(MOST_NATIVE_LOGS).collect();
    let mut all = sessions::last(&logs.join("launcher.log"));
    add_native(&mut all, &native_logs);
    let crashes = title.as_ref().and_then(|title| text_of(&title.join("crashes.log"))).unwrap_or_default();
    let mut records = sessions::crash_records(&crashes);
    sessions::add_crashes(&mut all, &records);
    let prepared: Vec<Session> = all.extract_if(.., |session| !session.play).collect();
    all.truncate(sessions::MOST);
    let settings_text = title.as_ref().and_then(|title| text_of(&title.join("settings.ini"))).unwrap_or_default();
    let kept = (kept_settings(&settings_text), data.as_ref().and_then(|data| changed(&settings::path(data))));

    // What is known of them already.
    let asked: Vec<(BTreeMap<&'static str, Value>, String)> = all
        .iter()
        .enumerate()
        .map(|(n, session)| (facts(session, n == 0, request, config.as_ref(), &kept), session.lines().collect::<Vec<_>>().join("\n")))
        .collect();
    let found = request.known.find(&known::Question { sessions: &asked, category: request.category, comment: &comment, version: updater::CURRENT_VERSION });

    let mut files = Files { list: Vec::new() };
    for (n, session) in all.iter().enumerate() {
        files.text(format!("sessions/session-{}.log", n + 1), &sessions::condensed(session), anonymizer);
    }
    if let Some(session) = prepared.first() {
        files.text("sessions/prepare-shaders.log", &sessions::condensed(session), anonymizer);
    }
    records.drain(..records.len().saturating_sub(MOST_CRASHES));
    files.text("crashes.log", &records.iter().flat_map(|(_, lines)| lines.iter().map(String::as_str)).collect::<Vec<_>>().join("\n"), anonymizer);
    if let Some(stalls) = data.as_ref().and_then(|data| text_of(&data.join("stalls.log"))) {
        let lines: Vec<&str> = stalls.lines().collect();
        files.text("stalls.log", &lines[lines.len().saturating_sub(STALL_LINES)..].join("\n"), anonymizer);
    }
    for path in native_logs.iter().chain([&start_log]) {
        if let (Some(text), Some(name)) = (text_of(path), path.file_name().and_then(|name| name.to_str())) {
            files.text(format!("native/{}", anonymizer.clean(name)), &sessions::condensed(&Session { play: true, text, ..Session::default() }), anonymizer);
        }
    }
    files.text("settings/settings.ini", &settings_text, anonymizer);
    if let Some(config) = &config {
        let mut launch = serde_json::to_value(&config.launch)?;
        if let Some(own) = launch.get_mut("mfgUnlocker") {
            *own = support::file_name_only(&config.launch.mfg_unlocker).into();
        }
        files.text("settings/launch.json", &serde_json::to_string_pretty(&clean(launch, anonymizer))?, anonymizer);
        let bindings = bindings::resolve_path(&config.paths.bindings, &config.paths.game_dir, request.base);
        files.text("settings/bindings.ini", &text_of(&bindings).unwrap_or_default(), anonymizer);
    }
    let (summary, _) = support::collect(request.base, request.hardware, request.launch_env, request.build_id)?;
    files.text("summary.txt", &summary, anonymizer);

    // The pictures, each under the session it was made in.
    let mut shown: Vec<Vec<String>> = vec![Vec::new(); all.len()];
    let mut pictures = 0;
    if let (Some(data), Some(look)) = (&data, request.pictures) {
        let mut bytes = 0;
        for picture in look(data, &kept.0) {
            let session = all.iter().position(|session| session.holds(picture.time));
            if session.is_none() && picture.time + NEW_PICTURE < now() {
                continue;
            }
            let Some(stem) = picture.path.file_stem().and_then(|stem| stem.to_str()) else { continue };
            let Ok(jpeg) = screenshots::jpeg(&picture.path) else { continue };
            if pictures == MOST_PICTURES || bytes + jpeg.len() > PICTURE_BYTES {
                break;
            }
            bytes += jpeg.len();
            pictures += 1;
            let name = match session {
                Some(session) => format!("screenshots/session-{}_{stem}.jpg", session + 1),
                None => format!("screenshots/{stem}.jpg"),
            };
            if let Some(session) = session {
                shown[session].push(name.clone());
            }
            files.list.push((name, jpeg));
        }
    }

    let (mods, proxies) = config.as_ref().map(modules).unwrap_or_default();
    let time = now();
    let told: Vec<Value> = all
        .iter()
        .zip(&asked)
        .zip(shown)
        .enumerate()
        .map(|(n, ((session, (facts, _)), screenshots))| {
            json!({
                "id": n + 1,
                "started": session.started().map(sessions::stamp),
                "ended": session.ended().map(sessions::stamp),
                "renderer": session.renderer(),
                "build": session.build(),
                "ending": session.end().name(),
                "message": session.verdict(),
                "exit_code": session.exit_code().map(|code| format!("0x{code:08x}")),
                "native_refused": session.native_refused(),
                "check": session.check_step(),
                "facts": facts,
                "log": format!("sessions/session-{}.log", n + 1),
                "screenshots": screenshots,
            })
        })
        .collect();
    let exe = config.as_ref().map(|config| config.paths.larp_exe.clone()).unwrap_or_default();
    let native_folder = native::folder(&exe);
    let mut about = Map::new();
    for (key, value) in [
        ("format", FORMAT.into()),
        ("category", request.category.into()),
        ("comment", comment.into()),
        ("created", sessions::stamp(time).into()),
        ("launcher", json!({ "version": updater::CURRENT_VERSION, "build": request.build_id })),
        (
            "engine",
            json!({
                "classic_build": updater::installed_build_id(&exe),
                "native_build": native_folder.as_deref().and_then(|folder| updater::installed_build_id(&folder.join(native::MAKER))),
                "chosen": config.as_ref().map(|config| &config.launch.engine),
                "native_folder": native_folder.is_some_and(|folder| folder.is_dir()),
            }),
        ),
        ("pc", serde_json::to_value(request.pc)?),
        ("checks", request.checks.iter().map(|check| json!({ "id": check.id, "status": check.status, "detail": check.detail })).collect()),
        ("mods", serde_json::to_value(&mods)?),
        ("proxies", serde_json::to_value(&proxies)?),
        ("sessions", told.into()),
        ("known", found.iter().map(|found| json!({ "id": found.id, "proven": found.proven, "session": found.session, "came_back": found.came_back })).collect()),
        ("check", Value::Null),
    ] {
        about.insert(key.into(), clean(value, anonymizer));
    }
    let names: Vec<Value> = files.list.iter().map(|(name, bytes)| json!({ "name": name, "size": bytes.len() })).collect();
    about.insert("files".into(), names.into());
    files.list.insert(0, ("report.json".into(), serde_json::to_vec_pretty(&about)?));

    let folder = folder(request.base);
    fs::create_dir_all(&folder).context("Creating the folder for reports")?;
    let stamp: String = sessions::stamp(time).replace('T', "-").chars().filter(|c| c.is_ascii_digit() || *c == '-').collect();
    let name = format!("{PREFIX}{stamp}.zip");
    let path = folder.join(&name);
    files.zip(&path)?;
    tidy(&folder);
    Ok(Report {
        name,
        size: fs::metadata(&path)?.len(),
        files: files.list.iter().map(|(name, bytes)| Entry { name: name.clone(), size: bytes.len() }).collect(),
        known: found,
        sessions: all.iter().map(Session::started).collect(),
        pictures,
        summary,
    })
}

/// Shows the report in its folder, ready to be dragged into a chat.
pub fn show(base: &Path, name: &str) -> Result<()> {
    let path = path_of(base, name)?;
    let explorer = std::env::var_os("WINDIR").map(PathBuf::from).context("The Windows folder could not be located")?.join("explorer.exe");
    let mut command = process::command(explorer);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // (Explorer wants the quotes around the path alone.)
        command.raw_arg(format!("/select,\"{}\"", path.display()));
    }
    #[cfg(not(windows))]
    command.arg(path);
    command.spawn().context("Opening the folder of the report")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    const DAY: &str = "2026-12-26T18:";

    /// A launcher's folder of a player called Jane Doe on the PC JANES-RIG, whose name is everywhere it can be.
    fn player() -> (tempfile::TempDir, Anonymizer) {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let data = base.join("data");
        let title = data.join(saves::TITLE);
        for folder in [&base.join("logs"), &title.join("saves"), &title.join("temp"), &base.join("game"), &base.join("bin").join("mods"), &base.join("bin").join("native")] {
            fs::create_dir_all(folder).unwrap();
        }
        let mut config = Config::default();
        config.paths.data_dir = data.clone();
        config.paths.cache_dir = base.join("cache");
        config.paths.game_dir = base.join("game");
        config.paths.larp_exe = base.join("bin").join("tequila.exe");
        config.launch.mfg_unlocker = PathBuf::from(r"C:\Users\Jane Doe\Desktop\MFGUnlocker.dll");
        fs::write(base.join("launcher-config.json"), serde_json::to_string(&config).unwrap()).unwrap();
        fs::write(base.join("bin").join("tequila.exe"), "MZ").unwrap();
        fs::write(base.join("bin").join("xinput1_4.dll"), "MZ proxy").unwrap();
        fs::write(base.join("bin").join("mods").join("Jane Doe.asi"), "MZ mod").unwrap();
        fs::write(base.join("game").join("bindings.ini"), "; made by jane doe\n[keys]\nforward = W\n").unwrap();
        fs::write(title.join("settings.ini"), "[picture]\nray_tracing = off\nscreenshot_folder = C:\\Users\\Jane Doe\\Shots\n").unwrap();
        fs::write(title.join("saves").join("SGTA50000"), "THE-SAVE").unwrap();
        fs::write(title.join("temp").join("a.dmp"), "THE-DUMP").unwrap();
        fs::write(title.join("crashes.log"), format!("unix time {}, process 7\nlarp: unhandled exception 0x80000003 at tequila.exe+0x56abfa5\n  in C:\\Users\\Jane Doe\\x.dll\n", sessions::time_in(&format!("{DAY}30:05Z")).unwrap())).unwrap();
        fs::write(data.join("stalls.log"), "stall: C:/Users/jane doe/x\n").unwrap();
        fs::write(
            base.join("logs").join("launcher.log"),
            format!(
                "[launcher] Play \u{2022} C:\\Users\\Jane Doe\\Games\\tequila.exe\n[stdout] {DAY}00:00.1Z  INFO tequila_pc::start: this version: aaaaaaaaaaaa-20261226000000\n[stdout] on JANES-RIG as JANE DOE, jane@doe.org, token=hunter2, pad \\\\?\\hid#vid_054c&pid_0ce6&mi_03#9&7cc23df&0&0000#{{x}}\n[stdout] {DAY}05:00.1Z  INFO x: end\n[launcher] Play finished\n\
                 [launcher] Play \u{2022} C:\\Users\\Jane Doe\\Games\\tequila.exe\n[launcher] Launcher 0.7.1 (b) {DAY}29:00Z\n[stdout] {DAY}30:00.1Z  INFO tequila_pc::start: this version: bbbbbbbbbbbb-20261226000000\n[launcher] Ended {DAY}30:06Z with 0x80000003\n[launcher] Game Assertion / Breakpoint (0x80000003): Check\n"
            ),
        )
        .unwrap();
        fs::write(base.join("logs").join("tequila-native.log"), format!("{DAY}40:00.1Z  INFO tequila_pc::start: this version: cccccccccccc-20261226000000\n{DAY}41:00.1Z  INFO x: C:\\Users\\Jane Doe\\y\n")).unwrap();
        let mut anonymizer = Anonymizer::new(Some(r"C:\Users\Jane Doe"), Some("Jane Doe"));
        anonymizer.add_name("JANES-RIG", "<PC>");
        (temp, anonymizer)
    }

    fn make_for(base: &Path, anonymizer: &Anonymizer, category: &str, pictures: Option<&dyn Fn(&Path, &Values) -> Vec<screenshots::Picture>>) -> Result<Report> {
        make(&Request {
            base,
            hardware: &crate::hardware::detect(),
            pc: &Pc { gpu: Some("NVIDIA GeForce RTX 4060".into()), ..Pc::default() },
            launch_env: &[("LARP_DATA_DIR".into(), r"C:\Users\Jane Doe\data".into())],
            build_id: "b",
            category,
            comment: "  Jane Doe says: it stops. jane@doe.org  ",
            pictures,
            checks: Vec::new(),
            known: &known::built_in(),
            anonymizer,
        })
    }

    fn opened(path: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut zip = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
        (0..zip.len())
            .map(|n| {
                let mut file = zip.by_index(n).unwrap();
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).unwrap();
                (file.name().to_owned(), bytes)
            })
            .collect()
    }

    #[test]
    fn a_report_has_what_helps_and_nothing_that_names_the_player() {
        let (temp, anonymizer) = player();
        let base = temp.path();
        let picture = |_: &Path, _: &Values| {
            let path = base.join("Tequila_2026-12-26_19-30-02.png");
            fs::write(&path, screenshots::PNG).unwrap();
            vec![screenshots::Picture { path, time: sessions::time_in(&format!("{DAY}30:02Z")).unwrap() }]
        };
        let report = make_for(base, &anonymizer, "crash", Some(&picture)).unwrap();
        let files = opened(&path_of(base, &report.name).unwrap());
        for (name, bytes) in &files {
            let text = format!("{name}\n{}", String::from_utf8_lossy(bytes)).to_lowercase();
            for secret in ["jane", "janes-rig", "doe.org", "hunter2", "7cc23df", "the-save", "the-dump"] {
                assert!(!text.contains(secret), "{secret} in {name}: {text}");
            }
        }
        for name in [
            "report.json", "summary.txt", "sessions/session-1.log", "sessions/session-2.log", "sessions/session-3.log", "crashes.log", "stalls.log",
            "native/tequila-native.log", "settings/settings.ini", "settings/launch.json", "settings/bindings.ini",
        ] {
            assert!(files.contains_key(name), "{name}");
        }
        assert_eq!(files.len(), report.files.len());
        let about: Value = serde_json::from_slice(&files["report.json"]).unwrap();
        assert_eq!((&about["format"], &about["category"]), (&json!(1), &json!("crash")));
        assert_eq!(about["comment"], "<USER> says: it stops. <EMAIL>");
        // The native game that ran without the launcher is the newest session, then the crash, then the good one.
        let told = |key: &str| about["sessions"].as_array().unwrap().iter().map(|s| s[key].clone()).collect::<Vec<_>>();
        assert_eq!(told("ending"), ["running", "crash", "closed"]);
        assert_eq!(told("build")[1], "bbbbbbbbbbbb-20261226000000");
        assert_eq!(told("exit_code")[1], "0x80000003");
        assert_eq!(told("started")[1], "2026-12-26T18:29:00Z");
        #[cfg(windows)]
        {
            assert_eq!(told("screenshots")[1], json!(["screenshots/session-2_Tequila_2026-12-26_19-30-02.jpg"]));
            assert!(files["screenshots/session-2_Tequila_2026-12-26_19-30-02.jpg"].starts_with(&[0xFF, 0xD8]));
        }
        assert_eq!(about["mods"][0]["name"], "<USER>.asi");
        assert_eq!((&about["proxies"][0]["name"], &about["proxies"][0]["where"]), (&json!("xinput1_4.dll"), &json!("beside tequila.exe")));
        // The address is in crashes.log alone, and it is a known one.
        assert_eq!((report.known[0].id.as_str(), report.known[0].proven, report.known[0].session), ("rays-off-crash", true, 2));
        assert_eq!(about["known"][0]["id"], "rays-off-crash");
        assert!(String::from_utf8_lossy(&files["settings/launch.json"]).contains("<path>"));
        // What it was made from is as it was.
        assert_eq!(fs::read(base.join("data").join(saves::TITLE).join("saves").join("SGTA50000")).unwrap(), b"THE-SAVE");
    }

    #[test]
    fn a_first_start_without_anything_can_be_reported_too() {
        let temp = tempfile::tempdir().unwrap();
        let report = make_for(temp.path(), &Anonymizer::new(None, None), "wont-start", None).unwrap();
        assert!(report.known.is_empty() && report.sessions.is_empty() && report.pictures == 0);
        assert_eq!(report.files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>(), ["report.json", "summary.txt"]);
        assert!(make_for(temp.path(), &Anonymizer::new(None, None), "money", None).is_err());
    }

    #[test]
    fn only_a_report_can_be_shown_and_old_ones_go() {
        let temp = tempfile::tempdir().unwrap();
        let reports = folder(temp.path());
        fs::create_dir_all(&reports).unwrap();
        for n in 10..25 {
            fs::write(reports.join(format!("{PREFIX}20261226-1000{n}.zip")), "x").unwrap();
        }
        fs::write(reports.join("mine.zip"), "x").unwrap();
        tidy(&reports);
        assert_eq!(fs::read_dir(&reports).unwrap().count(), MOST_REPORTS + 1);
        assert!(path_of(temp.path(), "tequila-report-20261226-100024.zip").is_ok());
        for name in ["mine.zip", "tequila-report-20261226-100010.zip", r"..\..\x.zip", r"tequila-report-..\x.zip"] {
            assert!(path_of(temp.path(), name).is_err(), "{name}");
        }
    }

    /// `TEQUILA_REPORT_BASE=<the launcher's folder> cargo test -- --ignored make_a_real_report --nocapture`: reads that
    /// folder and writes the report into a temporary one.
    #[test]
    #[ignore = "reads a real launcher's folder named by TEQUILA_REPORT_BASE"]
    fn make_a_real_report() {
        let from = PathBuf::from(std::env::var("TEQUILA_REPORT_BASE").expect("TEQUILA_REPORT_BASE"));
        let base = std::env::temp_dir().join("tequila-report-test");
        fs::create_dir_all(base.join("logs")).unwrap();
        let _ = fs::copy(from.join("launcher-config.json"), base.join("launcher-config.json"));
        for entry in fs::read_dir(from.join("logs")).unwrap().flatten().filter(|entry| entry.file_name().to_string_lossy().ends_with(".log")) {
            let to = base.join("logs").join(entry.file_name());
            let _ = fs::remove_file(&to);
            fs::hard_link(entry.path(), &to).or_else(|_| fs::copy(entry.path(), &to).map(drop)).unwrap();
        }
        let hardware = crate::hardware::detect();
        let begun = std::time::Instant::now();
        let report = make(&Request {
            base: &base,
            hardware: &hardware,
            pc: &pcinfo::look(&hardware, &base),
            launch_env: &[],
            build_id: env!("TEQUILA_BUILD_ID"),
            category: "crash",
            comment: "",
            pictures: Some(&screenshots::list),
            checks: Vec::new(),
            known: &known::built_in(),
            anonymizer: &Anonymizer::from_env(),
        })
        .unwrap();
        println!("{} KB in {:?}: {}", report.size >> 10, begun.elapsed(), folder(&base).join(&report.name).display());
        for file in &report.files {
            println!("{:>9} {}", file.size, file.name);
        }
        println!("{:?}", report.known);
    }
}
