//! drives support for kfiles.

use super::*;

// ----------------------------------------------------------------------------------------------
// Drives (/proc/mounts + statvfs + /dev/disk/by-label)
// ----------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Drive {
    pub name: SharedString,
    /// Mount point (empty for devices that are not mounted yet).
    pub path: PathBuf,
    pub total: u64,
    pub free: u64,
    pub device: Option<String>,
    /// Parent disk (e.g. /dev/sdb for /dev/sdb1) used for "safely remove".
    pub parent: Option<String>,
    pub mounted: bool,
    pub removable: bool,
    pub remote: bool,
}

/// One row of `lsblk -P` output.
#[derive(Clone, Debug, Default)]
pub struct BlockDev {
    pub path: String,
    pub label: String,
    pub fstype: String,
    pub size: u64,
    pub mountpoint: String,
    pub rm: bool,
    pub hotplug: bool,
    pub kind: String,
    pub model: String,
    pub pkname: String,
}

pub(crate) fn unescape_lsblk(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() + 0 && b[i + 1] == b'x' {
            if let Ok(v) = u8::from_str_radix(&s[i + 2..i + 4], 16) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `lsblk -P` (KEY="value" pairs, values with \xNN escapes).
pub fn parse_lsblk(text: &str) -> Vec<BlockDev> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut map: HashMap<&str, String> = HashMap::new();
        let mut rest = line.trim();
        while let Some(eq) = rest.find("=\"") {
            let key = rest[..eq].trim();
            let after = &rest[eq + 2..];
            let Some(end) = after.find('"') else { break };
            map.insert(key, unescape_lsblk(&after[..end]));
            rest = after[end + 1..].trim_start();
        }
        if map.is_empty() {
            continue;
        }
        let get = |k: &str| map.get(k).cloned().unwrap_or_default();
        out.push(BlockDev {
            path: get("PATH"),
            label: get("LABEL"),
            fstype: get("FSTYPE"),
            size: get("SIZE").parse().unwrap_or(0),
            mountpoint: get("MOUNTPOINT"),
            rm: get("RM") == "1",
            hotplug: get("HOTPLUG") == "1",
            kind: get("TYPE"),
            model: get("MODEL").trim().to_string(),
            pkname: get("PKNAME"),
        });
    }
    out
}

pub fn lsblk() -> Vec<BlockDev> {
    // Debug aid: KFILES_LSBLK_FILE=<captured `lsblk -P` output> pretends those devices exist.
    if let Some(f) = std::env::var_os("KFILES_LSBLK_FILE") {
        return parse_lsblk(&fs::read_to_string(f).unwrap_or_default());
    }
    Command::new("lsblk")
        .args(["-P", "-b", "-o", "NAME,PATH,LABEL,FSTYPE,SIZE,MOUNTPOINT,RM,HOTPLUG,TYPE,MODEL,PKNAME"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_lsblk(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

pub(crate) const MOUNTED_FS: [&str; 24] = [
    "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "ntfs", "ntfs3", "fuseblk", "vfat", "msdos", "exfat", "zfs",
    "jfs", "reiserfs", "udf", "iso9660", "hfsplus", "apfs", "bcachefs", "nfs", "nfs4", "cifs", "fuse.sshfs",
];
pub(crate) const MOUNTABLE_FS: [&str; 14] =
    ["vfat", "exfat", "ntfs", "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "udf", "iso9660", "hfsplus", "jfs", "reiserfs"];

pub(crate) fn human_label(b: &BlockDev) -> String {
    if !b.label.is_empty() {
        return b.label.clone();
    }
    format!("{} {}", format_size(b.size).replace(".0", ""), if b.rm || b.hotplug { "Removable media" } else { "Volume" })
}

/// Pure part of device discovery so it can be tested with captured `lsblk` and `/proc/mounts` text.
pub fn build_drives(
    mounts: &str,
    blocks: &[BlockDev],
    labels: &HashMap<PathBuf, String>,
    stat: &dyn Fn(&str) -> Option<(u64, u64)>,
) -> Vec<Drive> {
    let mut out: Vec<Drive> = Vec::new();
    for line in mounts.lines() {
        let mut f = line.split_whitespace();
        let (Some(dev), Some(mp), Some(fstype)) = (f.next(), f.next(), f.next()) else { continue };
        if !MOUNTED_FS.contains(&fstype) {
            continue;
        }
        let mp = mp.replace("\\040", " ");
        let blk = blocks.iter().find(|b| b.path == dev);
        let removable = blk.is_some_and(|b| b.rm || b.hotplug);
        let interesting = mp == "/"
            || mp == "/home"
            || mp.starts_with("/run/media/")
            || mp.starts_with("/media/")
            || mp.starts_with("/mnt/")
            || removable;
        if !interesting
            || out.iter().any(|d| d.path == Path::new(&mp) || (d.device.as_deref() == Some(dev) && dev.starts_with('/')))
        {
            continue;
        }
        let Some((free, total)) = stat(&mp) else { continue };
        if total == 0 {
            continue;
        }
        let dev_real = fs::canonicalize(dev).unwrap_or_else(|_| PathBuf::from(dev));
        let name = blk
            .filter(|b| !b.label.is_empty())
            .map(|b| b.label.clone())
            .or_else(|| labels.get(&dev_real).cloned())
            .unwrap_or_else(|| {
                if mp == "/" {
                    "Local disk".into()
                } else {
                    Path::new(&mp).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(mp.clone())
                }
            });
        out.push(Drive {
            name: name.into(),
            path: PathBuf::from(&mp),
            total,
            free,
            device: dev.starts_with('/').then(|| dev.to_string()),
            parent: blk.filter(|b| !b.pkname.is_empty()).map(|b| format!("/dev/{}", b.pkname)),
            mounted: true,
            removable,
            remote: matches!(fstype, "nfs" | "nfs4" | "cifs" | "fuse.sshfs"),
        });
    }
    // Plugged in but not mounted (KDE does not auto-mount): offer them like Dolphin does.
    for b in blocks {
        let hot = b.rm || b.hotplug;
        if !hot || !b.mountpoint.is_empty() || b.size == 0 || !MOUNTABLE_FS.contains(&b.fstype.as_str()) {
            continue;
        }
        if !(b.kind == "part" || b.kind == "disk" || b.kind == "rom") || out.iter().any(|d| d.device.as_deref() == Some(&b.path)) {
            continue;
        }
        out.push(Drive {
            name: human_label(b).into(),
            path: PathBuf::new(),
            total: b.size,
            free: 0,
            device: Some(b.path.clone()),
            parent: if b.pkname.is_empty() { Some(b.path.clone()) } else { Some(format!("/dev/{}", b.pkname)) },
            mounted: false,
            removable: true,
            remote: false,
        });
    }
    out
}

pub(crate) fn gvfs_dir() -> Option<PathBuf> {
    let rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    let p = rt.join("gvfs");
    p.is_dir().then_some(p)
}

/// Phones (MTP), network shares (SMB/SFTP) mounted through GVfs show up as FUSE directories.
pub(crate) fn gvfs_drives() -> Vec<Drive> {
    let Some(dir) = gvfs_dir() else { return Vec::new() };
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    rd.flatten()
        .map(|e| {
            let raw = e.file_name().to_string_lossy().into_owned();
            let (scheme, rest) = raw.split_once(':').unwrap_or(("", &raw));
            let host = rest
                .split(',')
                .find_map(|kv| kv.strip_prefix("host=").or_else(|| kv.strip_prefix("server=")))
                .unwrap_or(rest);
            let host = percent_decode(host).replace('_', " ");
            let phone = scheme == "mtp" || scheme == "gphoto2";
            Drive {
                name: if scheme.is_empty() { host } else { format!("{host} ({scheme})") }.into(),
                path: e.path(),
                total: 0,
                free: 0,
                device: None,
                parent: None,
                mounted: true,
                removable: phone,
                remote: !phone,
            }
        })
        .collect()
}

pub fn drives() -> Vec<Drive> {
    let blocks = lsblk();
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut labels: HashMap<PathBuf, String> = HashMap::new();
    if let Ok(rd) = fs::read_dir("/dev/disk/by-label") {
        for e in rd.flatten() {
            if let Ok(dev) = fs::canonicalize(e.path()) {
                labels.insert(dev, e.file_name().to_string_lossy().replace("\\x20", " "));
            }
        }
    }
    let stat = |mp: &str| rustix::fs::statvfs(mp).ok().map(|st| (st.f_bavail * st.f_frsize, st.f_blocks * st.f_frsize));
    let mut v = build_drives(&mounts, &blocks, &labels, &stat);
    v.extend(gvfs_drives());
    v.extend(kdeconnect_drives());
    v
}

pub(crate) fn qdbus_bin() -> Option<PathBuf> {
    which("qdbus6").or_else(|| which("qdbus"))
}

pub(crate) fn qdbus_call(args: &[&str]) -> Option<String> {
    let bin = qdbus_bin()?;
    let out = Command::new(bin).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(crate) fn kdeconnect_id(dev: &str) -> Option<&str> {
    dev.strip_prefix("kdeconnect:")
}

pub(crate) fn kdeconnect_sftp_path(id: &str) -> String {
    format!("/modules/kdeconnect/devices/{id}/sftp")
}

pub(crate) fn kdeconnect_mounted_path(id: &str) -> Option<PathBuf> {
    let sftp = kdeconnect_sftp_path(id);
    let mounted = qdbus_call(&["org.kde.kdeconnect", &sftp, "org.kde.kdeconnect.device.sftp.isMounted"])?;
    if mounted != "true" {
        return None;
    }
    let mp = qdbus_call(&["org.kde.kdeconnect", &sftp, "org.kde.kdeconnect.device.sftp.mountPoint"])?;
    let path = PathBuf::from(mp);
    path.is_dir().then_some(path)
}

/// Paired, reachable phones from KDE Connect. Dolphin lists these under Devices.
pub(crate) fn kdeconnect_drives() -> Vec<Drive> {
    let Some(list) = qdbus_call(&[
        "org.kde.kdeconnect",
        "/modules/kdeconnect",
        "org.kde.kdeconnect.daemon.devices",
        "true",
        "true",
    ]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for id in list.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let device_path = format!("/modules/kdeconnect/devices/{id}");
        let name = qdbus_call(&["org.kde.kdeconnect", &device_path, "org.kde.kdeconnect.device.name"])
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Phone".into());
        let mounted = kdeconnect_mounted_path(id);
        out.push(Drive {
            name: name.into(),
            path: mounted.clone().unwrap_or_default(),
            total: 0,
            free: 0,
            device: Some(format!("kdeconnect:{id}")),
            parent: None,
            mounted: mounted.is_some(),
            removable: true,
            remote: false,
        });
    }
    out
}

pub(crate) fn mount_kdeconnect(id: &str) -> Result<PathBuf, String> {
    if let Some(path) = kdeconnect_mounted_path(id) {
        return Ok(path);
    }
    let sftp = kdeconnect_sftp_path(id);
    let ok = qdbus_call(&["org.kde.kdeconnect", &sftp, "org.kde.kdeconnect.device.sftp.mountAndWait"])
        .ok_or_else(|| "KDE Connect is not running".to_string())?;
    if ok != "true" {
        let err = qdbus_call(&["org.kde.kdeconnect", &sftp, "org.kde.kdeconnect.device.sftp.getMountError"]).unwrap_or_default();
        return Err(if err.is_empty() { "Couldn't mount the phone".into() } else { err });
    }
    kdeconnect_mounted_path(id).ok_or_else(|| "Phone mounted, but the folder is missing".into())
}

pub(crate) fn unmount_kdeconnect(id: &str) -> Result<(), String> {
    let sftp = kdeconnect_sftp_path(id);
    qdbus_call(&["org.kde.kdeconnect", &sftp, "org.kde.kdeconnect.device.sftp.unmount"])
        .map(|_| ())
        .ok_or_else(|| "Couldn't unmount the phone".into())
}

/// Changes whenever a device appears, disappears or is (un)mounted.
pub fn device_signature() -> String {
    let mi = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mut names: Vec<String> = fs::read_dir("/sys/class/block")
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    if let Some(g) = gvfs_dir() {
        if let Ok(rd) = fs::read_dir(g) {
            names.extend(rd.flatten().map(|e| format!("gvfs:{}", e.file_name().to_string_lossy())));
        }
    }
    if let Some(list) = qdbus_call(&[
        "org.kde.kdeconnect",
        "/modules/kdeconnect",
        "org.kde.kdeconnect.daemon.devices",
        "true",
        "true",
    ]) {
        for id in list.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let mounted = kdeconnect_mounted_path(id).is_some();
            names.push(format!("kdeconnect:{id}:{mounted}"));
        }
    }
    names.sort();
    format!("{:x}|{}", md5::compute(mi.as_bytes()), names.join(","))
}

/// "Mounted /dev/sdb1 at /run/media/six/MY USB." -> "/run/media/six/MY USB"
pub fn parse_mounted_path(out: &str) -> Option<PathBuf> {
    let at = out.find(" at ")?;
    let p = out[at + 4..].trim().trim_end_matches('.').trim();
    (!p.is_empty()).then(|| PathBuf::from(p))
}

pub(crate) fn tool_error(o: &std::process::Output) -> String {
    let e = String::from_utf8_lossy(&o.stderr);
    let first = e.lines().find(|l| !l.trim().is_empty()).unwrap_or("operation failed").trim();
    first.trim_start_matches("Error mounting ").trim_start_matches("Error unmounting ").to_string()
}

/// Mounts through udisks (the same service Dolphin uses), so no root is needed.
pub fn mount_device(dev: &str) -> Result<PathBuf, String> {
    if let Some(id) = kdeconnect_id(dev) {
        return mount_kdeconnect(id);
    }
    if which("udisksctl").is_some() {
        let o = Command::new("udisksctl")
            .args(["mount", "--no-user-interaction", "-b", dev])
            .output()
            .map_err(|e| e.to_string())?;
        if o.status.success() {
            return parse_mounted_path(&String::from_utf8_lossy(&o.stdout)).ok_or_else(|| "mounted, but couldn't find where".into());
        }
        let msg = tool_error(&o);
        // "already mounted" is not an error for our purposes
        if let Some(p) = String::from_utf8_lossy(&o.stderr).split("mounted at `").nth(1).and_then(|r| r.split('\'').next()) {
            return Ok(PathBuf::from(p));
        }
        return Err(msg);
    }
    if which("gio").is_some() {
        let o = Command::new("gio").args(["mount", "-d", dev]).output().map_err(|e| e.to_string())?;
        if o.status.success() {
            let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
            for line in mounts.lines() {
                let mut f = line.split_whitespace();
                if f.next() == Some(dev) {
                    if let Some(mp) = f.next() {
                        return Ok(PathBuf::from(mp.replace("\\040", " ")));
                    }
                }
            }
        }
        return Err(tool_error(&o));
    }
    Err("Mounting needs udisks2 (udisksctl) or gio".into())
}

pub fn unmount_device(dev: &str, power_off: Option<&str>) -> Result<(), String> {
    if let Some(id) = kdeconnect_id(dev) {
        return unmount_kdeconnect(id);
    }
    if which("udisksctl").is_none() {
        return Err("Unmounting needs udisks2 (udisksctl)".into());
    }
    let o = Command::new("udisksctl")
        .args(["unmount", "--no-user-interaction", "-b", dev])
        .output()
        .map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(tool_error(&o));
    }
    if let Some(parent) = power_off {
        // Failing to power off (e.g. an internal disk) is harmless: the volume is unmounted.
        let _ = Command::new("udisksctl").args(["power-off", "--no-user-interaction", "-b", parent]).output();
    }
    Ok(())
}
