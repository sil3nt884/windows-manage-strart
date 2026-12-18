//! Sorts what is stored into kinds people recognise (personal documents, pictures, installers,
//! caches, …) and says, for each file, how safe it is to delete. The advice only guides review:
//! nothing is deleted here, and cleanup still goes through a reviewed removal plan with
//! quarantine.
//!
//! Where a file lives decides first (Windows, program folders, application data, temporary and
//! cache folders, Downloads); its extension decides the rest.

use std::path::Component;

use crate::Tree;

/// What a file is, in words people use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Documents,
    Pictures,
    Videos,
    Music,
    Archives,
    Installers,
    DiskImages,
    Temporary,
    Build,
    Programs,
    System,
    Other,
}

pub const KINDS: [Kind; 12] = [
    Kind::Documents,
    Kind::Pictures,
    Kind::Videos,
    Kind::Music,
    Kind::Archives,
    Kind::Installers,
    Kind::DiskImages,
    Kind::Temporary,
    Kind::Build,
    Kind::Programs,
    Kind::System,
    Kind::Other,
];

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Documents => "Personal documents",
            Kind::Pictures => "Pictures",
            Kind::Videos => "Videos",
            Kind::Music => "Music and audio",
            Kind::Archives => "Archives (zip, 7z, rar…)",
            Kind::Installers => "Installers and setup files",
            Kind::DiskImages => "Disk images",
            Kind::Temporary => "Temporary files, caches and logs",
            Kind::Build => "Code and build output",
            Kind::Programs => "Programs and app data",
            Kind::System => "Windows and system files",
            Kind::Other => "Other files",
        }
    }
}

/// How safe deleting is, safest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Advice {
    /// Recreated automatically or never needed again.
    Safe,
    /// Usually not needed any more, but worth a glance.
    Probably,
    /// Your own files: only you know.
    Check,
    /// Needed by Windows or a program.
    Keep,
}

pub const ADVICE: [Advice; 4] = [Advice::Safe, Advice::Probably, Advice::Check, Advice::Keep];

impl Advice {
    pub fn label(self) -> &'static str {
        match self {
            Advice::Safe => "Safe to delete",
            Advice::Probably => "Probably safe",
            Advice::Check => "Check first",
            Advice::Keep => "Keep",
        }
    }
}

/// One file's kind and advice. `group` is the temporary, cache or build folder the advice comes
/// from, when it comes from a folder rather than the file itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Class {
    pub kind: Kind,
    pub advice: Advice,
    pub reason: &'static str,
    pub group: Option<usize>,
}

/// Bytes and files of one kind, split by advice (indexed like [`ADVICE`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindTotal {
    pub kind: Kind,
    pub bytes: u64,
    pub files: u64,
    pub by_advice: [u64; 4],
}

/// A place where space can be freed: a whole temporary, cache or build folder, or one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spot {
    pub node: usize,
    pub kind: Kind,
    pub advice: Advice,
    pub reason: &'static str,
    pub bytes: u64,
    pub files: u64,
}

/// Where in the folder hierarchy a node sits, as far as advice is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Area {
    Plain,
    Downloads,
    WindowsDir,
    System,
    Programs,
    AppData,
    AppDataLocal,
    RecycleBin,
    /// Inside a temporary, cache or build folder: everything below shares its class.
    Folder(Class),
}

const TEMP_DIRS: &[&str] = &["temp", "tmp"];
const CACHE_DIRS: &[&str] = &[
    "cache",
    "caches",
    "cache2",
    "code cache",
    "gpucache",
    "dawncache",
    "grshadercache",
    "shadercache",
    "d3dscache",
    "inetcache",
    "crashdumps",
    "crashpad",
    "crashreports",
];

fn folder(kind: Kind, advice: Advice, reason: &'static str, at: Option<usize>) -> Area {
    Area::Folder(Class { kind, advice, reason, group: at })
}

/// The area below a folder called `name` (folded) at `depth` below the drive root.
fn enter(area: Area, name: &str, depth: usize, cache_tag: bool, at: Option<usize>) -> Area {
    match area {
        Area::Folder(_) | Area::RecycleBin | Area::System => return area,
        Area::WindowsDir => {
            return if TEMP_DIRS.contains(&name) {
                folder(Kind::Temporary, Advice::Safe, "in Windows' temporary-files folder", at)
            } else {
                Area::System
            };
        }
        _ => {}
    }
    if depth == 1 && area == Area::Plain {
        match name {
            "windows" => return Area::WindowsDir,
            "program files" | "program files (x86)" | "programdata" => return Area::Programs,
            "$recycle.bin" => return Area::RecycleBin,
            "system volume information" | "recovery" | "boot" | "$windows.~bt" | "$windows.~ws" | "$winreagent" => return Area::System,
            "windows.old" => return folder(Kind::System, Advice::Probably, "an earlier copy of Windows; remove it with Windows' Disk Cleanup", at),
            _ => {}
        }
    }
    let in_programs = area == Area::Programs;
    if cache_tag {
        return folder(Kind::Build, Advice::Safe, "a cache folder marked as safe to delete (CACHEDIR.TAG)", at);
    }
    if TEMP_DIRS.contains(&name) {
        let advice = if in_programs { Advice::Probably } else { Advice::Safe };
        return folder(Kind::Temporary, advice, "in a temporary-files folder", at);
    }
    if CACHE_DIRS.contains(&name) {
        let advice = if in_programs { Advice::Probably } else { Advice::Safe };
        return folder(Kind::Temporary, advice, "in a cache or crash-report folder; it is rebuilt when needed", at);
    }
    match (name, area) {
        ("logs", _) => folder(Kind::Temporary, Advice::Probably, "in a log folder", at),
        ("__pycache__", _) => folder(Kind::Build, Advice::Safe, "compiled Python cache, rebuilt automatically", at),
        ("node_modules", _) => folder(Kind::Build, Advice::Probably, "packages that npm install downloads again", at),
        ("downloads", Area::Plain) => Area::Downloads,
        ("appdata", Area::Plain) => Area::AppData,
        ("local", Area::AppData) => Area::AppDataLocal,
        ("programs", Area::AppDataLocal) => Area::Programs,
        (_, Area::AppDataLocal) => Area::AppData,
        _ => area,
    }
}

const fn class(kind: Kind, advice: Advice, reason: &'static str) -> Class {
    Class { kind, advice, reason, group: None }
}

fn classify_file(area: Area, name: &str, extension: Option<&str>, depth: usize) -> Class {
    match area {
        Area::Folder(c) => return c,
        Area::RecycleBin => return class(Kind::System, Advice::Keep, "in the Recycle Bin; empty the Recycle Bin to free it"),
        Area::System | Area::WindowsDir => return class(Kind::System, Advice::Keep, "part of Windows"),
        Area::Programs => return class(Kind::Programs, Advice::Keep, "part of an installed program"),
        _ => {}
    }
    if depth == 1 && matches!(name, "pagefile.sys" | "hiberfil.sys" | "swapfile.sys") {
        return class(Kind::System, Advice::Keep, "Windows' page or hibernation file");
    }
    let e = extension.unwrap_or_default();
    let downloads = area == Area::Downloads;
    match e {
        "tmp" | "temp" | "chk" | "dmp" | "mdmp" => return class(Kind::Temporary, Advice::Safe, "a temporary file or crash dump"),
        "log" | "etl" | "old" | "bak" => return class(Kind::Temporary, Advice::Probably, "a log or an old backup copy"),
        _ => {}
    }
    if matches!(area, Area::AppData | Area::AppDataLocal) {
        return class(Kind::Programs, Advice::Keep, "settings and data kept by a program");
    }
    match e {
        "exe" | "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" => {
            if downloads {
                class(Kind::Installers, Advice::Probably, "a setup file in Downloads; not needed once installed")
            } else if name.contains("setup") || name.contains("install") {
                class(Kind::Installers, Advice::Probably, "a setup file; not needed once installed")
            } else {
                class(Kind::Installers, Advice::Check, "a program outside the program folders")
            }
        }
        "dll" | "sys" | "ocx" | "drv" | "efi" | "mui" | "cpl" | "scr" => class(Kind::Programs, Advice::Keep, "part of a program"),
        "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "wim" | "esd" => {
            if downloads {
                class(Kind::DiskImages, Advice::Probably, "a downloaded disk image; usually not needed once used")
            } else {
                class(Kind::DiskImages, Advice::Check, "a disk image; it may hold a virtual machine")
            }
        }
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "cab" | "zst" => {
            class(Kind::Archives, Advice::Check, "an archive; check whether it has already been unpacked")
        }
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "flv" | "3gp" | "mts" => {
            class(Kind::Videos, Advice::Check, "your video")
        }
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "aiff" => class(Kind::Music, Advice::Check, "your music or recording"),
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "heic" | "heif" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "svg"
        | "ico" | "psd" => class(Kind::Pictures, Advice::Check, "your picture"),
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "pdf" | "txt" | "rtf" | "odt" | "ods" | "odp" | "md" | "csv" | "epub" | "pages"
        | "numbers" | "key" | "one" | "pst" | "ost" | "eml" | "msg" | "vcf" => class(Kind::Documents, Advice::Check, "your document"),
        "rs" | "c" | "h" | "cpp" | "hpp" | "cs" | "java" | "py" | "go" | "ts" | "tsx" | "js" | "jsx" | "css" | "html" | "json" | "toml" | "xml"
        | "yaml" | "yml" | "sql" | "rlib" | "pdb" | "lib" | "obj" | "o" | "a" | "class" | "jar" | "pyc" => {
            class(Kind::Build, Advice::Check, "source code or build output")
        }
        _ => class(Kind::Other, Advice::Check, "a file of another type"),
    }
}

/// Every file of a [`Tree`] sorted into a kind with advice.
#[derive(Debug, Clone)]
pub struct Sorted {
    classes: Vec<Option<Class>>,
}

impl Sorted {
    pub fn new(tree: &Tree) -> Self {
        let mut classes = vec![None; tree.nodes.len()];
        if tree.nodes.is_empty() {
            return Self { classes };
        }
        // The analysed folder's own place: walk its path from the drive root.
        let names: Vec<String> = tree
            .root_path
            .components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(n.to_string_lossy().to_lowercase()),
                _ => None,
            })
            .collect();
        let mut area = Area::Plain;
        for (d, name) in names.iter().enumerate() {
            let last = d + 1 == names.len();
            let tag = last && has_cache_tag(tree, 0);
            area = enter(area, name, d + 1, tag, last.then_some(0));
        }
        // Inside a temporary or cache folder above the analysed one: the analysed folder is the
        // place to clean, as far as this tree can show.
        if let Area::Folder(c) = &mut area {
            c.group = Some(0);
        }
        let mut stack = vec![(0usize, area, names.len())];
        while let Some((i, area, depth)) = stack.pop() {
            for &c in &tree.nodes[i].children {
                let n = &tree.nodes[c];
                let name = n.name.to_lowercase();
                if n.is_directory {
                    if n.is_reparse_point() {
                        continue;
                    }
                    stack.push((c, enter(area, &name, depth + 1, has_cache_tag(tree, c), Some(c)), depth + 1));
                } else if n.files == 1 {
                    classes[c] = Some(classify_file(area, &name, n.extension.as_deref(), depth + 1));
                }
            }
        }
        Self { classes }
    }

    /// The class of a file; `None` for folders and extra names of hard-linked files.
    pub fn class(&self, node: usize) -> Option<&Class> {
        self.classes.get(node)?.as_ref()
    }

    fn files<'a>(&'a self, tree: &'a Tree) -> impl Iterator<Item = (usize, &'a Class, u64)> + 'a {
        self.classes.iter().enumerate().filter_map(|(i, c)| c.as_ref().map(|c| (i, c, tree.nodes[i].size)))
    }

    /// Bytes per kind, largest first; kinds with no files are left out.
    pub fn kinds(&self, tree: &Tree) -> Vec<KindTotal> {
        let mut totals: Vec<KindTotal> = KINDS.iter().map(|&kind| KindTotal { kind, bytes: 0, files: 0, by_advice: [0; 4] }).collect();
        for (_, c, size) in self.files(tree) {
            let t = &mut totals[c.kind as usize];
            t.bytes += size;
            t.files += 1;
            t.by_advice[c.advice as usize] += size;
        }
        totals.retain(|t| t.files > 0);
        totals.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.kind.cmp(&b.kind)));
        totals
    }

    /// Bytes per advice (indexed like [`ADVICE`]).
    pub fn by_advice(&self, tree: &Tree) -> [u64; 4] {
        let mut out = [0; 4];
        for (_, c, size) in self.files(tree) {
            out[c.advice as usize] += size;
        }
        out
    }

    /// Files of one kind, largest first.
    pub fn files_of(&self, tree: &Tree, kind: Kind, limit: usize) -> Vec<usize> {
        let mut v: Vec<(usize, u64)> = self.files(tree).filter(|(_, c, _)| c.kind == kind).map(|(i, _, s)| (i, s)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v.into_iter().take(limit).map(|(i, _)| i).collect()
    }

    /// Where space can be freed: safe and probably-safe files, with those inside temporary,
    /// cache and build folders gathered into their folder. Safe places come first, each group
    /// largest first.
    pub fn spots(&self, tree: &Tree) -> Vec<Spot> {
        let mut out: Vec<Spot> = Vec::new();
        let mut at: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        for (i, c, size) in self.files(tree) {
            if c.advice > Advice::Probably {
                continue;
            }
            let node = c.group.unwrap_or(i);
            let slot = *at.entry(node).or_insert_with(|| {
                out.push(Spot { node, kind: c.kind, advice: c.advice, reason: c.reason, bytes: 0, files: 0 });
                out.len() - 1
            });
            out[slot].bytes += size;
            out[slot].files += 1;
        }
        out.retain(|s| s.bytes > 0);
        out.sort_by(|a, b| a.advice.cmp(&b.advice).then(b.bytes.cmp(&a.bytes)).then(a.node.cmp(&b.node)));
        out
    }

    /// What a folder holds, by kind, largest first.
    pub fn mix(&self, tree: &Tree, folder: usize) -> Vec<(Kind, u64)> {
        let mut bytes = [0u64; KINDS.len()];
        let mut stack = vec![folder];
        while let Some(i) = stack.pop() {
            if let Some(c) = self.class(i) {
                bytes[c.kind as usize] += tree.nodes[i].size;
            }
            stack.extend(&tree.nodes[i].children);
        }
        let mut v: Vec<(Kind, u64)> = KINDS.iter().map(|&k| (k, bytes[k as usize])).filter(|e| e.1 > 0).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }
}

fn has_cache_tag(tree: &Tree, folder: usize) -> bool {
    tree.nodes[folder].children.iter().any(|&c| !tree.nodes[c].is_directory && tree.nodes[c].name.eq_ignore_ascii_case("CACHEDIR.TAG"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::{ATTR_REPARSE, Node};

    /// A tree under `root` with the given files (paths relative to it, `\`-separated) and sizes.
    fn tree(root: &str, files: &[(&str, u64)]) -> Tree {
        let node = |name: &str, dir: bool, size: u64, parent: Option<usize>| Node {
            entry_id: 0,
            object_id: 0,
            parent,
            name: name.into(),
            extension: if dir { None } else { name.rfind('.').map(|d| name[d + 1..].to_lowercase()) },
            is_directory: dir,
            size,
            allocated: size,
            files: u64::from(!dir),
            attributes: 0,
            link_count: 1,
            modified_ft: None,
            children: Vec::new(),
        };
        let mut nodes = vec![node(root, true, 0, None)];
        for (path, size) in files {
            let parts: Vec<&str> = path.split('\\').collect();
            let mut at = 0;
            for (k, part) in parts.iter().enumerate() {
                let dir = k + 1 < parts.len();
                let found = nodes[at].children.iter().copied().find(|&c| nodes[c].name == *part);
                at = match found {
                    Some(c) => c,
                    None => {
                        nodes.push(node(part, dir, if dir { 0 } else { *size }, Some(at)));
                        let c = nodes.len() - 1;
                        nodes[at].children.push(c);
                        c
                    }
                };
            }
        }
        Tree {
            root_path: PathBuf::from(root),
            nodes,
            allocation_estimated: 0,
            hard_links_skipped: 0,
            compressed_files: 0,
            sparse_files: 0,
            reparse_points: 0,
        }
    }

    fn find(t: &Tree, path: &str) -> usize {
        (0..t.nodes.len()).find(|&i| t.path_of(i) == t.root_path.join(path)).unwrap_or_else(|| panic!("{path} not in the tree"))
    }

    fn of(t: &Tree, s: &Sorted, path: &str) -> (Kind, Advice) {
        let c = s.class(find(t, path)).unwrap();
        (c.kind, c.advice)
    }

    #[test]
    fn personal_files_are_sorted_by_kind_and_need_checking() {
        let t = tree(
            r"C:\Users\me",
            &[
                (r"Documents\tax.pdf", 10),
                (r"Documents\notes.TXT", 1),
                (r"Pictures\beach.jpg", 20),
                (r"Videos\trip.mkv", 300),
                (r"Music\song.flac", 30),
                (r"Desktop\stuff.zip", 40),
                (r"Desktop\random.xyz", 5),
                (r"Desktop\noext", 5),
            ],
        );
        let s = Sorted::new(&t);
        assert_eq!(of(&t, &s, r"Documents\tax.pdf"), (Kind::Documents, Advice::Check));
        assert_eq!(of(&t, &s, r"Documents\notes.TXT"), (Kind::Documents, Advice::Check), "extensions ignore case");
        assert_eq!(of(&t, &s, r"Pictures\beach.jpg"), (Kind::Pictures, Advice::Check));
        assert_eq!(of(&t, &s, r"Videos\trip.mkv"), (Kind::Videos, Advice::Check));
        assert_eq!(of(&t, &s, r"Music\song.flac"), (Kind::Music, Advice::Check));
        assert_eq!(of(&t, &s, r"Desktop\stuff.zip"), (Kind::Archives, Advice::Check));
        assert_eq!(of(&t, &s, r"Desktop\random.xyz"), (Kind::Other, Advice::Check));
        assert_eq!(of(&t, &s, r"Desktop\noext"), (Kind::Other, Advice::Check));
        assert!(s.class(0).is_none() && s.class(find(&t, "Documents")).is_none(), "folders have no class");

        let kinds = s.kinds(&t);
        assert_eq!(kinds[0].kind, Kind::Videos, "largest first");
        assert_eq!(kinds.iter().find(|k| k.kind == Kind::Other).unwrap().files, 2);
        assert!(kinds.iter().all(|k| k.files > 0), "empty kinds are left out");
        assert!(s.spots(&t).is_empty(), "nothing personal is suggested for deletion");
    }

    #[test]
    fn temporary_cache_and_build_folders_are_safe_and_gathered() {
        let t = tree(
            r"C:\Users\me",
            &[
                (r"AppData\Local\Temp\a.dat", 100),
                (r"AppData\Local\Temp\sub\b.dat", 50),
                (r"AppData\Local\Google\Chrome\User Data\Default\Cache\Cache_Data\f_1", 70),
                (r"AppData\Local\Google\Chrome\User Data\Default\Preferences", 3),
                (r"AppData\Roaming\Code\logs\main.log", 9),
                (r"code\app\target\CACHEDIR.TAG", 1),
                (r"code\app\target\debug\app.exe", 400),
                (r"code\app\src\main.rs", 2),
                (r"code\web\node_modules\left-pad\package.json", 6),
                (r"code\py\__pycache__\m.pyc", 4),
                (r"Desktop\crash.dmp", 30),
                (r"Desktop\old.log", 8),
            ],
        );
        let s = Sorted::new(&t);
        assert_eq!(of(&t, &s, r"AppData\Local\Temp\sub\b.dat"), (Kind::Temporary, Advice::Safe));
        assert_eq!(of(&t, &s, r"AppData\Local\Google\Chrome\User Data\Default\Cache\Cache_Data\f_1"), (Kind::Temporary, Advice::Safe));
        assert_eq!(of(&t, &s, r"AppData\Local\Google\Chrome\User Data\Default\Preferences"), (Kind::Programs, Advice::Keep), "app settings stay");
        assert_eq!(of(&t, &s, r"AppData\Roaming\Code\logs\main.log"), (Kind::Temporary, Advice::Probably));
        assert_eq!(of(&t, &s, r"code\app\target\debug\app.exe"), (Kind::Build, Advice::Safe), "CACHEDIR.TAG marks a cache");
        assert_eq!(of(&t, &s, r"code\app\src\main.rs"), (Kind::Build, Advice::Check));
        assert_eq!(of(&t, &s, r"code\web\node_modules\left-pad\package.json"), (Kind::Build, Advice::Probably));
        assert_eq!(of(&t, &s, r"code\py\__pycache__\m.pyc"), (Kind::Build, Advice::Safe));
        assert_eq!(of(&t, &s, r"Desktop\crash.dmp"), (Kind::Temporary, Advice::Safe));
        assert_eq!(of(&t, &s, r"Desktop\old.log"), (Kind::Temporary, Advice::Probably));

        let spots: Vec<(PathBuf, Advice, u64, u64)> = s.spots(&t).iter().map(|p| (t.path_of(p.node), p.advice, p.bytes, p.files)).collect();
        let root = PathBuf::from(r"C:\Users\me");
        assert_eq!(
            spots,
            vec![
                (root.join(r"code\app\target"), Advice::Safe, 401, 2),
                (root.join(r"AppData\Local\Temp"), Advice::Safe, 150, 2),
                (root.join(r"AppData\Local\Google\Chrome\User Data\Default\Cache"), Advice::Safe, 70, 1),
                (root.join(r"Desktop\crash.dmp"), Advice::Safe, 30, 1),
                (root.join(r"code\py\__pycache__"), Advice::Safe, 4, 1),
                (root.join(r"AppData\Roaming\Code\logs"), Advice::Probably, 9, 1),
                (root.join(r"Desktop\old.log"), Advice::Probably, 8, 1),
                (root.join(r"code\web\node_modules"), Advice::Probably, 6, 1),
            ],
            "folders are listed whole, safe first, then largest first"
        );
        let advice = s.by_advice(&t);
        assert_eq!(advice[Advice::Safe as usize], 401 + 150 + 70 + 30 + 4);
        assert_eq!(advice[Advice::Keep as usize], 3);
    }

    #[test]
    fn downloads_installers_and_images_are_probably_safe() {
        let t = tree(
            r"C:\Users\me",
            &[
                (r"Downloads\ChromeSetup.exe", 10),
                (r"Downloads\tool.msi", 20),
                (r"Downloads\ubuntu.iso", 900),
                (r"Downloads\photos.zip", 50),
                (r"Downloads\letter.docx", 2),
                (r"Desktop\portable.exe", 7),
                (r"Desktop\vs_installer.exe", 8),
                (r"VMs\dev.vhdx", 5000),
            ],
        );
        let s = Sorted::new(&t);
        assert_eq!(of(&t, &s, r"Downloads\ChromeSetup.exe"), (Kind::Installers, Advice::Probably));
        assert_eq!(of(&t, &s, r"Downloads\tool.msi"), (Kind::Installers, Advice::Probably));
        assert_eq!(of(&t, &s, r"Downloads\ubuntu.iso"), (Kind::DiskImages, Advice::Probably));
        assert_eq!(of(&t, &s, r"Downloads\photos.zip"), (Kind::Archives, Advice::Check));
        assert_eq!(of(&t, &s, r"Downloads\letter.docx"), (Kind::Documents, Advice::Check));
        assert_eq!(of(&t, &s, r"Desktop\portable.exe"), (Kind::Installers, Advice::Check));
        assert_eq!(of(&t, &s, r"Desktop\vs_installer.exe"), (Kind::Installers, Advice::Probably));
        assert_eq!(of(&t, &s, r"VMs\dev.vhdx"), (Kind::DiskImages, Advice::Check), "a virtual machine's disk is never suggested");
        assert_eq!(s.files_of(&t, Kind::Installers, 10).iter().map(|&i| t.nodes[i].name.as_str()).collect::<Vec<_>>(), [
            "tool.msi",
            "ChromeSetup.exe",
            "vs_installer.exe",
            "portable.exe"
        ]);
        assert_eq!(s.files_of(&t, Kind::Installers, 1).len(), 1);
    }

    #[test]
    fn windows_and_program_folders_are_kept() {
        let t = tree(
            r"C:\",
            &[
                (r"Windows\System32\kernel32.dll", 100),
                (r"Windows\System32\drivers\etc\hosts", 1),
                (r"Windows\Temp\x.tmp", 40),
                (r"Windows\Logs\cbs.log", 30),
                (r"Program Files\App\app.exe", 50),
                (r"Program Files\App\readme.txt", 1),
                (r"Program Files\App\cache\c.bin", 6),
                (r"ProgramData\Vendor\db.sqlite", 9),
                (r"Users\me\AppData\Local\Programs\Tool\tool.exe", 12),
                (r"Users\me\AppData\Roaming\App\settings.json", 2),
                (r"Windows.old\Windows\explorer.exe", 700),
                (r"pagefile.sys", 4000),
                (r"$Recycle.Bin\S-1-5-21\$Rabc.mp4", 80),
            ],
        );
        let s = Sorted::new(&t);
        assert_eq!(of(&t, &s, r"Windows\System32\kernel32.dll"), (Kind::System, Advice::Keep));
        assert_eq!(of(&t, &s, r"Windows\System32\drivers\etc\hosts"), (Kind::System, Advice::Keep));
        assert_eq!(of(&t, &s, r"Windows\Temp\x.tmp"), (Kind::Temporary, Advice::Safe));
        assert_eq!(of(&t, &s, r"Windows\Logs\cbs.log"), (Kind::System, Advice::Keep), "Windows' own logs are left to Windows");
        assert_eq!(of(&t, &s, r"Program Files\App\app.exe"), (Kind::Programs, Advice::Keep));
        assert_eq!(of(&t, &s, r"Program Files\App\readme.txt"), (Kind::Programs, Advice::Keep));
        assert_eq!(of(&t, &s, r"Program Files\App\cache\c.bin"), (Kind::Temporary, Advice::Probably));
        assert_eq!(of(&t, &s, r"ProgramData\Vendor\db.sqlite"), (Kind::Programs, Advice::Keep));
        assert_eq!(of(&t, &s, r"Users\me\AppData\Local\Programs\Tool\tool.exe"), (Kind::Programs, Advice::Keep));
        assert_eq!(of(&t, &s, r"Users\me\AppData\Roaming\App\settings.json"), (Kind::Programs, Advice::Keep));
        assert_eq!(of(&t, &s, r"Windows.old\Windows\explorer.exe"), (Kind::System, Advice::Probably));
        assert_eq!(of(&t, &s, "pagefile.sys"), (Kind::System, Advice::Keep));
        assert_eq!(of(&t, &s, r"$Recycle.Bin\S-1-5-21\$Rabc.mp4"), (Kind::System, Advice::Keep));
    }

    #[test]
    fn the_analysed_folders_own_place_counts() {
        // Analysing a temporary folder or Downloads directly still knows where it is.
        let t = tree(r"C:\Users\me\AppData\Local\Temp", &[(r"x\y.dat", 10)]);
        let s = Sorted::new(&t);
        assert_eq!(s.class(find(&t, r"x\y.dat")).unwrap().group, Some(0));
        assert_eq!(s.spots(&t)[0].node, 0, "the analysed folder itself is the place to clean");
        let t = tree(r"C:\Users\me\AppData\Local\Temp\job", &[(r"x\y.dat", 10), ("z.dat", 5)]);
        let s = Sorted::new(&t);
        assert_eq!(s.spots(&t).len(), 1, "below a temporary folder, the analysed folder is one place");
        assert_eq!((s.spots(&t)[0].node, s.spots(&t)[0].bytes), (0, 15));
        let t = tree(r"C:\Users\me\Downloads", &[("setup.exe", 10)]);
        assert_eq!(of(&t, &Sorted::new(&t), "setup.exe"), (Kind::Installers, Advice::Probably));
        let t = tree(r"C:\Windows", &[(r"System32\a.dll", 1)]);
        assert_eq!(of(&t, &Sorted::new(&t), r"System32\a.dll"), (Kind::System, Advice::Keep));
    }

    #[test]
    fn links_are_not_followed_and_hard_links_count_once() {
        let mut t = tree(r"C:\Users\me", &[(r"Link\a.tmp", 5), (r"Docs\b.tmp", 6), (r"Docs\b2.tmp", 6)]);
        let link = find(&t, "Link");
        t.nodes[link].attributes = ATTR_REPARSE;
        let extra = find(&t, r"Docs\b2.tmp");
        t.nodes[extra].files = 0;
        let s = Sorted::new(&t);
        assert!(s.class(find(&t, r"Link\a.tmp")).is_none());
        assert!(s.class(extra).is_none());
        assert_eq!(s.by_advice(&t)[Advice::Safe as usize], 6);
    }

    #[test]
    fn a_folders_mix_is_largest_first() {
        let t = tree(r"C:\Users\me", &[(r"Stuff\a.jpg", 10), (r"Stuff\b.mp4", 30), (r"Stuff\deep\c.png", 25), (r"Other\d.pdf", 99)]);
        let s = Sorted::new(&t);
        assert_eq!(s.mix(&t, find(&t, "Stuff")), vec![(Kind::Pictures, 35), (Kind::Videos, 30)]);
        assert!(s.mix(&t, find(&t, r"Stuff\deep")).len() == 1);
    }
}
