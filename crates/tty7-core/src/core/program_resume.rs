//! Local Codex support for Program Resume Protocol revision 0.6 (OSC 7577).
//! <https://www.superlogical.com/rex/docs/build/program-resume>

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

pub const TOKEN_ENV: &str = "OSC7577_TOKEN";
pub const EXEC_FLAG: &str = "--program-resume";
const MAX_BYTES: usize = 8192;

/// `None` means an older/nonparticipating program. `Cleared` deliberately
/// prevents the legacy session-id fallback from reviving an obsolete chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResumeState {
    Ready(Record),
    Cleared,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    attempt: String,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    uid: u32,
    executable: FileIdentity,
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ResumeRecord([redacted])")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

#[cfg(unix)]
fn file_identity(path: &Path) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt as _;
    let m = fs::metadata(path)?;
    if !m.is_file()
        || m.mode() & 0o111 == 0
        || m.mode() & 0o6022 != 0
        || (m.uid() != uid() && m.uid() != 0)
    {
        return Err(io::Error::other("unsafe resume executable"));
    }
    Ok(FileIdentity {
        dev: m.dev(),
        ino: m.ino(),
        len: m.len(),
        modified: (m.mtime(), m.mtime_nsec()),
        changed: (m.ctime(), m.ctime_nsec()),
    })
}

#[cfg(not(unix))]
fn file_identity(_: &Path) -> io::Result<FileIdentity> {
    Err(io::Error::other("program resume is only supported on Unix"))
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(unix)]
fn uid() -> u32 {
    unsafe { libc::geteuid() }
}
#[cfg(not(unix))]
fn uid() -> u32 {
    0
}

fn codex_id(argv: &[String]) -> Option<&str> {
    if !(argv.len() == 3 || (argv.len() == 4 && argv[3] == "--no-daemon"))
        || argv[1] != "resume"
        || uuid::Uuid::parse_str(&argv[2]).is_err()
        || !Path::new(&argv[0]).is_absolute()
        || Path::new(&argv[0]).file_name()?.to_str()? != "codex"
    {
        return None;
    }
    Some(&argv[2])
}

impl Record {
    pub fn session_id(&self) -> Option<&str> {
        codex_id(&self.argv)
    }

    pub fn validate(&self) -> io::Result<()> {
        if uid() == 0
            || self.uid != uid()
            || self.session_id().is_none()
            || uuid::Uuid::parse_str(&self.attempt)
                .ok()
                .is_none_or(|id| id.to_string() != self.attempt)
            || !self.cwd.is_absolute()
            || !self.cwd.is_dir()
            || self
                .cwd
                .to_str()
                .is_none_or(|s| s.chars().any(char::is_control))
            || self.argv.iter().any(|s| s.chars().any(char::is_control))
            || file_identity(Path::new(&self.argv[0]))? != self.executable
        {
            return Err(io::Error::other("resume record is no longer eligible"));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Owner {
    pub uid: u32,
    pub started: u64,
    pub executable: PathBuf,
    pub cwd: PathBuf,
}

/// Tokens only cross a daemon exec through the existing anonymous handoff
/// descriptor, never through machine.json or a named file.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Tracker {
    token: Option<String>,
    pub record: Option<ResumeState>,
    owner: Option<(u32, u64)>,
    last_time: u64,
    exited_at: Option<u64>,
}

impl Tracker {
    pub fn new() -> Self {
        // Two independent v4 UUIDs provide 244 random bits without a new dependency.
        Self {
            token: Some(format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            )),
            ..Self::default()
        }
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    pub fn accept(
        &mut self,
        payload: &[u8],
        now: u64,
        owner: impl Fn(u32) -> Option<Owner>,
    ) -> bool {
        let Some(token) = &self.token else {
            return false;
        };
        let Some(body) = payload
            .strip_prefix(b"7577;")
            .and_then(|s| std::str::from_utf8(s).ok())
        else {
            return false;
        };
        if body.len() > MAX_BYTES {
            return false;
        }
        let Some((signed, mac)) = body.rsplit_once(":mac=") else {
            return false;
        };
        let expected = Sha256::new()
            .chain_update(signed)
            .chain_update(b":")
            .chain_update(token)
            .finalize();
        let expected = hex(&expected);
        if mac.len() != expected.len()
            || mac
                .bytes()
                .zip(expected.bytes())
                .fold(0u8, |diff, (a, b)| diff | (a ^ b))
                != 0
        {
            return false;
        }
        // Authenticate and check time before letting even invalid content
        // remove the owner's previous record.
        let times: Vec<_> = signed
            .split(':')
            .filter_map(|p| p.strip_prefix("time="))
            .collect();
        let Some(time) = times.first().and_then(|s| positive(s)) else {
            return false;
        };
        if now.abs_diff(time) > 60 {
            return false;
        }
        let pids: Vec<_> = signed
            .split(':')
            .filter_map(|p| p.strip_prefix("pid="))
            .collect();
        let Some(pid) = pids
            .first()
            .and_then(|s| positive(s))
            .and_then(|p| u32::try_from(p).ok())
            .filter(|&p| p <= i32::MAX as u32)
        else {
            return false;
        };
        if self.owner.is_some_and(|(p, _)| p == pid) && time < self.last_time {
            return false;
        }
        let Some(owner) = owner(pid) else {
            // A normal quit can leave its last authenticated bytes in the
            // PTY after the process disappears. An already known owner can
            // still revoke its record, but can never register a new command.
            if self.owner.is_some_and(|(known, _)| known == pid) {
                self.record = Some(ResumeState::Cleared);
                self.last_time = time;
                return true;
            }
            return false;
        };
        if owner.uid != uid()
            || owner.uid == 0
            || owner.executable.file_name().is_none_or(|n| n != "codex")
        {
            return false;
        }
        let parsed = parse(signed).and_then(|fields| {
            if fields.get("clear") == Some(&"1") && !fields.contains_key("argv") {
                return Some(None);
            }
            if fields.contains_key("clear") {
                return None;
            }
            let argv: Vec<String> = fields
                .get("argv")?
                .split(',')
                .map(decode)
                .collect::<Option<_>>()?;
            if argv.len() > 64 || codex_id(&argv).is_none() {
                return None;
            }
            let exe = fs::canonicalize(&argv[0]).ok()?;
            if exe != fs::canonicalize(&owner.executable).ok()? {
                return None;
            }
            let cwd = fields
                .get("cwd")
                .map(|s| decode(s).map(PathBuf::from))
                .unwrap_or_else(|| Some(owner.cwd.clone()))?;
            if !cwd.is_absolute() || !cwd.is_dir() || exe.starts_with(fs::canonicalize(&cwd).ok()?)
            {
                return None;
            }
            let executable = file_identity(&exe).ok()?;
            Some(Some(Record {
                attempt: uuid::Uuid::new_v4().to_string(),
                argv,
                cwd,
                uid: owner.uid,
                executable,
            }))
        });
        self.record = Some(match parsed.flatten() {
            Some(record) => ResumeState::Ready(record),
            None => ResumeState::Cleared,
        });
        self.owner = Some((pid, owner.started));
        self.last_time = time;
        self.exited_at = None;
        true
    }

    pub fn expire(&mut self, now: u64, started: impl Fn(u32) -> Option<u64>) -> bool {
        if self.record == Some(ResumeState::Cleared) {
            return false;
        }
        let Some((pid, birth)) = self.owner else {
            return false;
        };
        if started(pid) == Some(birth) {
            self.exited_at = None;
            return false;
        }
        let exited = *self.exited_at.get_or_insert(now);
        if now.saturating_sub(exited) < 2 {
            return false;
        }
        self.record = Some(ResumeState::Cleared);
        true
    }
}

fn positive(s: &str) -> Option<u64> {
    if s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|&n| n > 0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn local_owner(pid: u32, shell: u32) -> Option<Owner> {
    if !crate::daemon::procinfo::descends_from(pid, shell) {
        return None;
    }
    let session = unsafe { libc::getsid(shell as i32) };
    if session <= 0 || unsafe { libc::getsid(pid as i32) } != session {
        return None;
    }
    process_owner(pid)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn local_owner(_: u32, _: u32) -> Option<Owner> {
    None
}

#[cfg(target_os = "macos")]
fn process_owner(pid: u32) -> Option<Owner> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    if unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut _ as *mut libc::c_void,
            size,
        )
    } != size
    {
        return None;
    }
    let mut path = [0u8; 4096];
    let n = unsafe { libc::proc_pidpath(pid as i32, path.as_mut_ptr().cast(), path.len() as u32) };
    if n <= 0 {
        return None;
    }
    let executable = PathBuf::from(
        std::str::from_utf8(&path[..n as usize])
            .ok()?
            .trim_end_matches('\0'),
    );
    let mut vinfo: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&vinfo) as i32;
    if unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            &mut vinfo as *mut _ as *mut libc::c_void,
            size,
        )
    } != size
    {
        return None;
    }
    let cwd = PathBuf::from(
        unsafe { std::ffi::CStr::from_ptr(vinfo.pvi_cdir.vip_path.as_ptr().cast()) }
            .to_str()
            .ok()?,
    );
    Some(Owner {
        uid: info.pbi_uid,
        started: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        executable,
        cwd,
    })
}

#[cfg(target_os = "linux")]
fn process_owner(pid: u32) -> Option<Owner> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let tail = stat.get(stat.rfind(')')? + 1..)?;
    let started = tail.split_whitespace().nth(19)?.parse().ok()?;
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let uid = status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    Some(Owner {
        uid,
        started,
        executable: fs::read_link(format!("/proc/{pid}/exe")).ok()?,
        cwd: fs::read_link(format!("/proc/{pid}/cwd")).ok()?,
    })
}

pub(crate) fn owner_started(pid: u32) -> Option<u64> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        process_owner(pid).map(|o| o.started)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

fn decode(s: &str) -> Option<String> {
    let value = String::from_utf8(STANDARD.decode(s).ok()?).ok()?;
    (!value.chars().any(char::is_control)).then_some(value)
}

fn parse(body: &str) -> Option<HashMap<&str, &str>> {
    let mut fields = HashMap::new();
    for pair in body.split(':') {
        let (key, value) = pair.split_once('=')?;
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_lowercase())
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b))
            || fields.insert(key, value).is_some()
        {
            return None;
        }
    }
    positive(fields.get("pid")?)?;
    positive(fields.get("time")?)?;
    if fields.contains_key("mac") {
        return None;
    }
    if fields.get("need").is_some_and(|need| {
        need.split(',').any(|k| {
            !matches!(
                k,
                "pid" | "time" | "argv" | "cwd" | "clear" | "need" | "mac"
            )
        })
    }) {
        return None;
    }
    Some(fields)
}

/// Return a command containing only our executable and a random ticket. The
/// externally supplied argv stays in a private data file and never in shell source.
pub fn prepare(record: &Record, helper: &Path) -> io::Result<String> {
    record.validate()?;
    let base =
        super::config::config_dir_path().ok_or_else(|| io::Error::other("no config directory"))?;
    let ticket = record.attempt.clone();
    write_ticket(&base, &ticket, record)?;
    Ok(format!(
        "{} {EXEC_FLAG} {ticket}",
        super::shell_quote::quote_for_shell(&helper.to_string_lossy(), None)
    ))
}

fn ticket_dir(base: &Path) -> io::Result<PathBuf> {
    let dir = base.join("program-resume");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let m = fs::symlink_metadata(&dir)?;
        if !m.is_dir() || m.uid() != uid() || m.mode() & 0o077 != 0 {
            return Err(io::Error::other("unsafe resume ticket directory"));
        }
    }
    Ok(dir)
}

fn write_ticket(base: &Path, ticket: &str, record: &Record) -> io::Result<()> {
    let dir = ticket_dir(base)?;
    let path = dir.join(ticket);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    // Keep a zero-byte claim after consuming the payload. A failed or
    // interrupted attempt cannot be re-created from the same saved report.
    options
        .open(dir.join(format!("{ticket}.attempt")))?
        .sync_all()?;
    let mut f = options.open(path)?;
    f.write_all(&serde_json::to_vec(record).map_err(io::Error::other)?)?;
    f.sync_all()
}

fn take_ticket(base: &Path, ticket: &str) -> io::Result<Record> {
    if uuid::Uuid::parse_str(ticket).is_err() || ticket.contains('/') {
        return Err(io::Error::other("invalid resume ticket"));
    }
    let path = ticket_dir(base)?.join(ticket);
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let f = options.open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let m = f.metadata()?;
        if !m.is_file() || m.uid() != uid() || m.mode() & 0o077 != 0 || m.nlink() != 1 {
            return Err(io::Error::other("unsafe resume ticket"));
        }
    }
    // Consume before execution, including validation/exec failures: never
    // retry the same attempt automatically after another terminal restart.
    fs::remove_file(path)?;
    let mut bytes = Vec::new();
    f.take((MAX_BYTES * 2) as u64).read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

pub fn execute_ticket(ticket: &str) -> io::Result<()> {
    let base =
        super::config::config_dir_path().ok_or_else(|| io::Error::other("no config directory"))?;
    let record = take_ticket(&base, ticket)?;
    record.validate()?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let error = std::process::Command::new(&record.argv[0])
            .args(&record.argv[1..])
            .current_dir(&record.cwd)
            .exec();
        return Err(error);
    }
    #[cfg(not(unix))]
    Err(io::Error::other("program resume is only supported on Unix"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    const ID: &str = "01a22bfd-78c3-7360-8465-2811cfec935c";
    fn sign(body: &str, token: &str) -> Vec<u8> {
        let mac = Sha256::new()
            .chain_update(body)
            .chain_update(b":")
            .chain_update(token)
            .finalize();
        format!("7577;{body}:mac={}", hex(&mac)).into_bytes()
    }
    fn owner(_: u32) -> Option<Owner> {
        Some(Owner {
            uid: uid(),
            started: 1,
            executable: "/opt/bin/codex".into(),
            cwd: "/".into(),
        })
    }
    fn tracker() -> Tracker {
        Tracker {
            token: Some("test-token-never-used-in-production".into()),
            ..Tracker::default()
        }
    }
    fn report(t: &Tracker, body: &str) -> Vec<u8> {
        sign(body, t.token().unwrap())
    }

    #[test]
    fn tokens_are_private_and_unique() {
        let a = Tracker::new();
        let b = Tracker::new();
        assert_ne!(a.token(), b.token());
        assert_eq!(a.token().unwrap().len(), 64);
    }
    #[test]
    fn bad_auth_time_and_replay_leave_existing_state_untouched() {
        let mut t = tracker();
        let body = "pid=10:time=100:clear=1";
        assert!(!t.accept(&sign(body, "wrong"), 100, owner));
        assert!(!t.accept(&report(&t, body), 161, owner));
        assert_eq!(t.record, None);
        assert!(t.accept(&report(&t, body), 100, owner));
        assert!(!t.accept(&report(&t, "pid=10:time=99:clear=1"), 100, owner));
        assert_eq!(t.last_time, 100);
    }
    #[test]
    fn authenticated_invalid_records_clear_but_unknown_owners_do_not() {
        for tail in [
            "clear=2",
            "clear=1:argv=eA==",
            "clear=1:clear=1",
            "clear=1:need=future",
            "argv=%%%",
            "clear=1:pid=10",
            "clear=1:time=100",
        ] {
            let mut t = tracker();
            let wire = report(&t, &format!("pid=10:time=100:{tail}"));
            assert!(!t.accept(&wire, 100, |_| None));
            assert_eq!(t.record, None);
            assert!(t.accept(&wire, 100, owner), "{tail}");
            assert_eq!(t.record, Some(ResumeState::Cleared));
        }
    }
    #[test]
    fn only_named_codex_resumes_are_eligible() {
        let argv = vec!["/opt/bin/codex".into(), "resume".into(), ID.into()];
        assert_eq!(codex_id(&argv), Some(ID));
        for extra in ["--yolo", "--last", "$(touch x)"] {
            let mut a = argv.clone();
            a.push(extra.into());
            assert_eq!(codex_id(&a), None);
        }
        let mut a = argv;
        a.push("--no-daemon".into());
        assert_eq!(codex_id(&a), Some(ID));
    }
    #[test]
    fn owner_exit_and_pid_reuse_clear_after_shutdown_grace() {
        let mut t = tracker();
        t.owner = Some((10, 5));
        t.record = None;
        assert!(!t.expire(100, |_| Some(5)));
        assert!(!t.expire(100, |_| Some(6)));
        assert!(!t.expire(101, |_| None));
        assert!(t.expire(102, |_| None));
        assert_eq!(t.record, Some(ResumeState::Cleared));
    }
    #[test]
    fn strict_decoding_and_required_extensions() {
        assert!(decode("AA==").is_none());
        assert!(decode("/w==").is_none());
        assert!(parse("pid=1:time=1:clear=1:extra=anything").is_some());
        assert!(parse("pid=1:time=1:clear=1:need=extra").is_none());
        assert!(parse("pid=01:time=1:clear=1").is_none());
    }

    fn fixture() -> (tempfile::TempDir, Owner, Vec<String>) {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let cwd = dir.path().join("work");
        fs::create_dir(&cwd).unwrap();
        let exe = bin.join("codex");
        fs::write(&exe, b"test executable, never run").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let argv = vec![exe.to_str().unwrap().into(), "resume".into(), ID.into()];
        (
            dir,
            Owner {
                uid: uid(),
                started: 7,
                executable: exe,
                cwd,
            },
            argv,
        )
    }

    fn saved_record(owner: &Owner, argv: Vec<String>) -> Record {
        Record {
            attempt: uuid::Uuid::new_v4().to_string(),
            executable: file_identity(&owner.executable).unwrap(),
            argv,
            cwd: owner.cwd.clone(),
            uid: owner.uid,
        }
    }

    #[test]
    fn valid_report_changes_sessions_then_clear_prevents_legacy_restore() {
        let (_dir, owner, argv) = fixture();
        let mut t = tracker();
        let body = format!(
            "pid=10:time=100:argv={}",
            argv.iter()
                .map(|a| STANDARD.encode(a))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(t.accept(&report(&t, &body), 100, |_| Some(owner.clone())));
        let Some(ResumeState::Ready(record)) = &t.record else {
            panic!("saved resume")
        };
        assert_eq!(record.argv, argv);
        assert_eq!(record.cwd, owner.cwd);
        record.validate().unwrap();
        let next = body.replace(
            &STANDARD.encode(ID),
            &STANDARD.encode("01a22bfd-78c3-7360-8465-2811cfec935d"),
        );
        assert!(t.accept(&report(&t, &next), 100, |_| Some(owner.clone())));
        assert!(
            matches!(&t.record, Some(ResumeState::Ready(r)) if r.session_id().unwrap().ends_with('d'))
        );
        assert!(
            t.accept(&report(&t, "pid=10:time=100:clear=1"), 100, |_| Some(
                owner.clone()
            ))
        );
        assert_eq!(t.record, Some(ResumeState::Cleared));
    }

    #[test]
    fn another_panes_token_and_foreign_process_cannot_replace_a_record() {
        let (_dir, owner, argv) = fixture();
        let mut t = tracker();
        t.record = Some(ResumeState::Ready(saved_record(&owner, argv)));
        let original = t.record.clone();
        assert!(!t.accept(
            &sign("pid=10:time=100:clear=1", "another-pane"),
            100,
            |_| Some(owner.clone())
        ));
        let mut foreign = owner;
        foreign.uid = uid().wrapping_add(1);
        assert!(
            !t.accept(&report(&t, "pid=10:time=100:clear=1"), 100, |_| Some(
                foreign.clone()
            ))
        );
        assert_eq!(t.record, original);
    }

    #[test]
    fn a_final_clear_is_honored_when_the_owner_exits_before_the_tty_is_drained() {
        let (_dir, owner, argv) = fixture();
        let mut t = tracker();
        t.owner = Some((10, owner.started));
        t.record = Some(ResumeState::Ready(saved_record(&owner, argv)));
        let wire = report(&t, "pid=10:time=100:clear=1");
        assert!(t.accept(&wire, 100, |_| None));
        assert_eq!(t.record, Some(ResumeState::Cleared));
    }

    #[test]
    fn invalid_paths_controls_extensions_and_argv_clear_authenticated_owner() {
        let (_dir, owner, argv) = fixture();
        let encoded = argv
            .iter()
            .map(|a| STANDARD.encode(a))
            .collect::<Vec<_>>()
            .join(",");
        for suffix in [
            format!("argv={encoded}:cwd={}", STANDARD.encode("relative")),
            format!("argv={encoded}:cwd={}", STANDARD.encode("/bad\npath")),
            format!("argv={encoded}:mac=duplicate"),
            format!("argv={encoded}:need=future"),
        ] {
            let mut t = tracker();
            t.record = Some(ResumeState::Ready(saved_record(&owner, argv.clone())));
            assert!(t.accept(
                &report(&t, &format!("pid=10:time=100:{suffix}")),
                100,
                |_| Some(owner.clone())
            ));
            assert_eq!(t.record, Some(ResumeState::Cleared));
        }
    }

    #[test]
    fn tickets_are_private_consumed_once_and_not_automatically_retried() {
        use std::os::unix::fs::MetadataExt as _;
        let (dir, owner, argv) = fixture();
        let record = saved_record(&owner, argv);
        let ticket = &record.attempt;
        write_ticket(dir.path(), ticket, &record).unwrap();
        let path = dir.path().join("program-resume").join(ticket);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let loaded = take_ticket(dir.path(), ticket).unwrap();
        assert_eq!(record, loaded);
        assert!(!path.exists());
        assert!(take_ticket(dir.path(), ticket).is_err());
        assert!(write_ticket(dir.path(), ticket, &record).is_err());
        assert!(take_ticket(dir.path(), "../../config.json").is_err());
    }

    #[test]
    fn changed_executable_missing_directory_and_other_user_disable_restore() {
        let (_dir, owner, argv) = fixture();
        let mut record = saved_record(&owner, argv);
        record.validate().unwrap();
        record.uid = uid().wrapping_add(1);
        assert!(record.validate().is_err());
        record.uid = uid();
        record.cwd.push("missing");
        assert!(record.validate().is_err());
        record.cwd.pop();
        fs::write(&owner.executable, b"changed executable").unwrap();
        assert!(record.validate().is_err());
    }

    #[test]
    fn private_ticket_directory_rejects_symlinks() {
        let (dir, owner, argv) = fixture();
        let record = saved_record(&owner, argv);
        std::os::unix::fs::symlink(&owner.cwd, dir.path().join("program-resume")).unwrap();
        assert!(write_ticket(dir.path(), &record.attempt, &record).is_err());
    }

    #[test]
    fn registration_survives_persistence_without_pane_credentials() {
        let (_dir, owner, argv) = fixture();
        let record = ResumeState::Ready(saved_record(&owner, argv));
        let text = serde_json::to_string(&record).unwrap();
        assert!(!text.contains(TOKEN_ENV));
        assert!(!text.contains("token"));
        assert_eq!(serde_json::from_str::<ResumeState>(&text).unwrap(), record);
    }

    #[test]
    fn restarting_retains_protocol_state_and_does_not_backfill_an_obsolete_id() {
        use super::super::{
            cli_agent::CLIAgent,
            machine::{AgentFacts, Machine, MachineStore, PaneRecord},
        };
        let (dir, owner, argv) = fixture();
        for state in [
            ResumeState::Ready(saved_record(&owner, argv)),
            ResumeState::Cleared,
        ] {
            let path = dir.path().join("machine.json");
            let mut pane = PaneRecord::new(7577);
            pane.agent = Some(AgentFacts {
                program_resume: Some(state.clone()),
                agent: CLIAgent::Codex,
                session_id: None,
                launch_argv: Some(vec!["codex".into(), "resume".into(), ID.into()]),
                status: None,
            });
            fs::write(
                &path,
                serde_json::to_vec(&Machine {
                    panes: vec![pane],
                    ..Machine::default()
                })
                .unwrap(),
            )
            .unwrap();
            let store = MachineStore::open(&path);
            let agent = store.pane(7577).unwrap().agent.unwrap();
            assert_eq!(agent.program_resume, Some(state));
            assert_eq!(
                agent.session_id, None,
                "the old launch command must not supersede a protocol decision"
            );
            store.note_pane_facts(7577, |p| {
                p.agent.as_mut().unwrap().program_resume = Some(ResumeState::Cleared)
            });
            store.flush();
            assert_eq!(
                MachineStore::open(&path)
                    .pane(7577)
                    .unwrap()
                    .agent
                    .unwrap()
                    .program_resume,
                Some(ResumeState::Cleared)
            );
        }
    }

    #[test]
    fn executor_child() {
        if let Ok(ticket) = std::env::var("TTY7_TEST_RESUME_TICKET") {
            execute_ticket(&ticket).unwrap();
        }
    }

    #[test]
    fn executor_preserves_arguments_and_never_evaluates_the_executable_path() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, mut owner, _) = fixture();
        let bin = dir.path().join("bin ' $(touch injected); ");
        fs::create_dir(&bin).unwrap();
        owner.executable = bin.join("codex");
        let source = dir.path().join("report.rs");
        fs::write(&source, "fn main() { println!(\"{}\", std::env::args().skip(1).collect::<Vec<_>>().join(\" \")); }").unwrap();
        let compiled = std::process::Command::new("rustc")
            .arg(&source)
            .arg("-o")
            .arg(&owner.executable)
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        fs::set_permissions(&owner.executable, fs::Permissions::from_mode(0o700)).unwrap();
        let argv = vec![
            owner.executable.to_str().unwrap().into(),
            "resume".into(),
            ID.into(),
        ];
        let record = saved_record(&owner, argv);
        write_ticket(dir.path(), &record.attempt, &record).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "core::program_resume::tests::executor_child",
                "--nocapture",
            ])
            .env("TTY7_CONFIG_DIR", dir.path())
            .env("TTY7_TEST_RESUME_TICKET", &record.attempt)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "status={:?}; stdout={}; stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains(&format!("resume {ID}")));
        assert!(!owner.cwd.join("injected").exists());
        assert!(take_ticket(dir.path(), &record.attempt).is_err());
    }

    /// A copied test executable named `codex` acts as a native reporter for
    /// the daemon's real PTY integration test. Normal test runs return at once.
    #[test]
    fn pty_reporter_child() {
        if std::env::current_exe()
            .unwrap()
            .file_name()
            .is_none_or(|n| n != "codex")
        {
            return;
        }
        let token = std::env::var(TOKEN_ENV).unwrap();
        let exe = std::env::current_exe().unwrap();
        let cwd = std::env::current_dir().unwrap();
        let mut id = ID.to_string();
        for step in 0..3 {
            let body = if step == 2 {
                format!("pid={}:time={}:clear=1", std::process::id(), now())
            } else {
                format!(
                    "pid={}:time={}:argv={},{},{}:cwd={}",
                    std::process::id(),
                    now(),
                    STANDARD.encode(exe.to_str().unwrap()),
                    STANDARD.encode("resume"),
                    STANDARD.encode(&id),
                    STANDARD.encode(cwd.to_str().unwrap())
                )
            };
            let wire = sign(&body, &token);
            // Deliberately fragment a report across writes.
            std::io::stdout().write_all(b"\x1b]").unwrap();
            std::io::stdout().flush().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
            std::io::stdout().write_all(&wire).unwrap();
            std::io::stdout().write_all(b"\x1b\\").unwrap();
            std::io::stdout().flush().unwrap();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            id = "01a22bfd-78c3-7360-8465-2811cfec935d".to_string();
        }
    }
}
