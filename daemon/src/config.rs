use std::fs;
use std::io;
use std::path::PathBuf;

use crate::policy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Stop,
    Disable,
}

pub struct Paths {
    pub moddir: PathBuf,
    pub data: PathBuf,
    pub blacklist: PathBuf,
    pub modefile: PathBuf,
    pub lock: PathBuf,
    pub pidfile: PathBuf,
    pub log: PathBuf,
    pub circuit: PathBuf,
    pub packages_list: PathBuf,
    /// Must exist to allow mode=disable at all.
    pub allow_disable: PathBuf,
    /// Boot may keep disable mode only if this + allow_disable exist.
    #[allow(dead_code)] // read via boot_disable_allowed; also enforced in service.sh
    pub allow_disable_on_boot: PathBuf,
    /// Opt-in: BINDER_FREEZE before cgroup (full tombstone path). Default off.
    pub allow_binder_freeze: PathBuf,
}

impl Paths {
    pub fn discover() -> Self {
        let moddir = std::env::var_os("MODDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/adb/modules/ksu-bgfreeze"));
        let data = PathBuf::from("/data/adb/ksu-bgfreeze");
        let mut blacklist = data.join("blacklist.txt");
        if !blacklist.is_file() {
            blacklist = moddir.join("config/blacklist.txt");
        }
        Self {
            modefile: data.join("mode"),
            lock: data.join("daemon.lock"),
            pidfile: data.join("daemon.pid"),
            log: PathBuf::from("/data/local/tmp/ksu-bgfreeze.log"),
            circuit: data.join("circuit.open"),
            packages_list: PathBuf::from("/data/system/packages.list"),
            allow_disable: data.join("allow-disable"),
            allow_disable_on_boot: data.join("allow-disable-on-boot"),
            allow_binder_freeze: data.join("allow-binder-freeze"),
            blacklist,
            data,
            moddir,
        }
    }

    pub fn disable_allowed(&self) -> bool {
        self.allow_disable.is_file()
    }

    pub fn binder_freeze_allowed(&self) -> bool {
        self.allow_binder_freeze.is_file()
    }

    /// Boot may keep disable only when both allow files exist (service.sh also enforces).
    #[allow(dead_code)] // service.sh mirrors this; unit-tested
    pub fn boot_disable_allowed(&self) -> bool {
        policy::boot_disable_allowed(
            self.allow_disable.is_file(),
            self.allow_disable_on_boot.is_file(),
        )
    }
}

pub struct Settings {
    pub mode: Mode,
}

impl Settings {
    pub fn load(paths: &Paths) -> io::Result<Self> {
        let mut s = Self { mode: Mode::Stop };
        s.reload_mode(paths)?;
        Ok(s)
    }

    pub fn reload_mode(&mut self, paths: &Paths) -> io::Result<()> {
        let circuit = paths.circuit.is_file();
        let allow = paths.disable_allowed();
        let raw = fs::read_to_string(&paths.modefile).unwrap_or_else(|_| "stop".into());
        let next = policy::parse_mode(&raw, circuit, allow);
        // Hard gate: refuse disable without allow file — rewrite modefile to stop.
        if !circuit
            && matches!(raw.trim(), "disable" | "tombstone" | "hail")
            && !allow
        {
            let _ = fs::write(&paths.modefile, b"stop\n");
        }
        self.mode = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_paths(tag: &str) -> (Paths, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "bgfreeze-cfg-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let data = root.join("data");
        let moddir = root.join("mod");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&moddir).unwrap();
        let paths = Paths {
            moddir: moddir.clone(),
            data: data.clone(),
            blacklist: data.join("blacklist.txt"),
            modefile: data.join("mode"),
            lock: data.join("daemon.lock"),
            pidfile: data.join("daemon.pid"),
            log: data.join("log"),
            circuit: data.join("circuit.open"),
            packages_list: data.join("packages.list"),
            allow_disable: data.join("allow-disable"),
            allow_disable_on_boot: data.join("allow-disable-on-boot"),
            allow_binder_freeze: data.join("allow-binder-freeze"),
        };
        (paths, root)
    }

    #[test]
    fn reload_disable_without_allow_rewrites_stop() {
        let (paths, root) = temp_paths("noallow");
        fs::write(&paths.modefile, b"disable\n").unwrap();
        let mut s = Settings { mode: Mode::Stop };
        s.reload_mode(&paths).unwrap();
        assert_eq!(s.mode, Mode::Stop);
        assert_eq!(fs::read_to_string(&paths.modefile).unwrap().trim(), "stop");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reload_disable_with_allow() {
        let (paths, root) = temp_paths("allow");
        fs::write(&paths.modefile, b"disable\n").unwrap();
        fs::write(&paths.allow_disable, b"1\n").unwrap();
        let mut s = Settings { mode: Mode::Stop };
        s.reload_mode(&paths).unwrap();
        assert_eq!(s.mode, Mode::Disable);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn circuit_forces_stop_even_with_allow() {
        let (paths, root) = temp_paths("circuit");
        fs::write(&paths.modefile, b"disable\n").unwrap();
        fs::write(&paths.allow_disable, b"1\n").unwrap();
        fs::write(&paths.circuit, b"trip\n").unwrap();
        let mut s = Settings { mode: Mode::Disable };
        s.reload_mode(&paths).unwrap();
        assert_eq!(s.mode, Mode::Stop);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn binder_gate_and_boot_disable_files() {
        let (paths, root) = temp_paths("gates");
        assert!(!paths.binder_freeze_allowed());
        assert!(!paths.boot_disable_allowed());
        fs::write(&paths.allow_binder_freeze, b"1\n").unwrap();
        fs::write(&paths.allow_disable, b"1\n").unwrap();
        assert!(paths.binder_freeze_allowed());
        assert!(!paths.boot_disable_allowed());
        fs::write(&paths.allow_disable_on_boot, b"1\n").unwrap();
        assert!(paths.boot_disable_allowed());
        let _ = fs::remove_dir_all(root);
    }
}
