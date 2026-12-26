//! Snapshot a visible Shell item or focused selection before the wheel takes focus.
//! Never fall back to another window, a hidden tab, a folder or the clipboard.
use std::{
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
use windows::{
    core::{w, Interface, PCWSTR},
    Win32::{
        Foundation::{HWND, POINT},
        Storage::FileSystem::{GetDriveTypeW, FILE_FLAGS_AND_ATTRIBUTES},
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IDispatch,
                IServiceProvider, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
            },
            SystemServices::{SFGAO_FILESYSTEM, SFGAO_FOLDER, SFGAO_LINK},
            Variant::{VARIANT, VT_I4},
            WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE},
        },
        UI::{Accessibility::*, Shell::*, WindowsAndMessaging::*},
    },
};

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Source {
    top: HWND,
    focus: HWND,
    tab: Option<HWND>, // None is desktop only. Unknown Explorer tabs are rejected.
}

fn only<T>(choices: impl IntoIterator<Item = T>) -> Result<T> {
    let mut choices = choices.into_iter();
    let one = choices.next().ok_or("no_match")?;
    if choices.next().is_some() {
        return Err("ambiguous");
    }
    Ok(one)
}

struct Candidate<T> {
    top: HWND,
    tab: HWND,
    value: T,
}
fn match_tab<T>(source: Source, candidates: Vec<Candidate<T>>) -> Result<T> {
    let tab = source.tab.ok_or("missing_tab")?;
    only(
        candidates
            .into_iter()
            .filter(|c| c.top == source.top && c.tab == tab)
            .map(|c| c.value),
    )
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    view: HWND,
    paths: Vec<PathBuf>,
    /// The file under the pointer, also when the whole selection is taken.
    hit: Option<PathBuf>,
}

/// What a capture found: the files to convert, and the one under the pointer.
pub(crate) struct Captured {
    pub paths: Vec<PathBuf>,
    pub hit: Option<PathBuf>,
}

// Check foreground, focus and tab on both sides of each independent Shell read.
fn stable_selection(
    mut source: impl FnMut() -> Result<Source>,
    mut read: impl FnMut(Source) -> Result<Snapshot>,
) -> Result<Snapshot> {
    let origin = source()?;
    let first = read(origin)?;
    if source()? != origin {
        return Err("source_changed");
    }
    if first.paths.is_empty() {
        return Err("empty");
    }
    let second = read(origin)?;
    if source()? != origin {
        return Err("source_changed");
    }
    if first != second {
        return Err("selection_changed");
    }
    Ok(first)
}

/// Whether the pointer is over an Explorer window or the desktop.
pub(crate) fn over_shell(x: i32, y: i32) -> bool {
    source(POINT { x, y }).is_ok()
}

/// The folder shown by the Explorer window or desktop in front, for the
/// clipboard wheel. Err when another program is in front: its keys are its
/// own. None for a view with no folder on disk, such as a library or search.
pub(crate) fn front_folder() -> Result<Option<PathBuf>> {
    let _apartment = Apartment::init()?;
    // SAFETY: the window handles are only passed back to Win32, and all
    // Shell interfaces stay in this thread's apartment.
    unsafe {
        let top = GetForegroundWindow();
        let mut buf = [0; 128];
        let len = GetClassNameW(top, &mut buf) as usize;
        let tab = match String::from_utf16_lossy(&buf[..len]).as_str() {
            "Progman" | "WorkerW" => None,
            "CabinetWClass" | "ExploreWClass" => Some(active_tab(top)?),
            _ => return Err("outside_explorer"),
        };
        let origin = Source {
            top,
            tab,
            focus: HWND::default(),
        };
        let shell = services(|s| Ok(s.shell.clone()))?;
        let active = if tab.is_some() {
            explorer(&shell, origin)?
        } else {
            desktop(&shell)?
        };
        let folder: IFolderView2 = active.cast().map_err(|_| "folder_view")?;
        Ok(folder_dir(&folder).filter(|dir| dir.is_dir()))
    }
}

/// Call on a worker thread. Only paths leave the COM apartment, never interfaces.
/// This is a selection snapshot, not permission to skip the engine's input checks.
pub(crate) fn capture(x: i32, y: i32) -> Result<Captured> {
    let _apartment = Apartment::init()?;
    let point = POINT { x, y };
    let result =
        stable_selection(|| source(point), |origin| read(origin, point)).map(|s| Captured {
            paths: s.paths,
            hit: s.hit,
        });
    if result.is_err() {
        // Explorer may have restarted. Ask for fresh services next time.
        SERVICES.with(|s| s.take());
    }
    result
}

/// Creating these costs most of a capture, so the wheel thread keeps them.
/// They are bound to that thread's apartment and never leave it.
struct Services {
    shell: IShellWindows,
    automation: IUIAutomation,
}
thread_local! {
    static SERVICES: std::cell::RefCell<Option<Services>> = const { std::cell::RefCell::new(None) };
}

fn services<T>(use_them: impl FnOnce(&Services) -> Result<T>) -> Result<T> {
    SERVICES.with(|cell| {
        if cell.borrow().is_none() {
            // SAFETY: called inside the apartment that capture holds open.
            let made = unsafe {
                Services {
                    shell: CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)
                        .map_err(|_| "shell")?,
                    automation: CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL)
                        .map_err(|_| "automation")?,
                }
            };
            *cell.borrow_mut() = Some(made);
        }
        use_them(cell.borrow().as_ref().ok_or("services")?)
    })
}

/// Joins this thread to a single-threaded apartment until dropped. The wheel
/// thread holds one for its whole life, so the services above stay usable.
pub(crate) struct Apartment(());
impl Apartment {
    pub(crate) fn init() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .map_err(|_| "sta")?;
        Ok(Self(()))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

unsafe fn active_tab(top: HWND) -> Result<HWND> {
    let mut visible = Vec::new();
    let mut last = None;
    for _ in 0..=256 {
        let Ok(tab) = FindWindowExW(Some(top), last, w!("ShellTabWindowClass"), PCWSTR::null())
        else {
            return only(visible);
        };
        if IsWindowVisible(tab).as_bool() {
            visible.push(tab);
        }
        last = Some(tab);
    }
    Err("tab_limit")
}

fn source(point: POINT) -> Result<Source> {
    unsafe {
        let top = GetAncestor(WindowFromPoint(point), GA_ROOT);
        let thread = GetWindowThreadProcessId(top, None);
        if thread == 0 {
            return Err("no_foreground");
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(thread, &mut info).map_err(|_| "focus_unknown")?;
        let mut buf = [0; 128];
        let len = GetClassNameW(top, &mut buf) as usize;
        let tab = match String::from_utf16_lossy(&buf[..len]).as_str() {
            "Progman" | "WorkerW" => None,
            "CabinetWClass" | "ExploreWClass" => Some(active_tab(top)?),
            _ => return Err("outside_explorer"),
        };
        Ok(Source {
            top,
            tab,
            focus: if GetForegroundWindow() == top && info.hwndActive == top {
                info.hwndFocus
            } else {
                HWND::default()
            },
        })
    }
}

// All Shell interfaces stay in the calling STA. No selection is read during resolution.
unsafe fn number(n: i32) -> VARIANT {
    let mut value = VARIANT::default();
    (*value.Anonymous.Anonymous).vt = VT_I4;
    (*value.Anonymous.Anonymous).Anonymous.lVal = n;
    value
}
unsafe fn browser(dispatch: IDispatch) -> Result<IShellBrowser> {
    let provider: IServiceProvider = dispatch.cast().map_err(|_| "provider")?;
    provider
        .QueryService(&SID_STopLevelBrowser)
        .map_err(|_| "browser")
}
unsafe fn desktop(shell: &IShellWindows) -> Result<IShellView> {
    let dispatch = shell
        .FindWindowSW(
            &number(CSIDL_DESKTOP as i32),
            &VARIANT::default(),
            SWC_DESKTOP,
            &mut 0,
            SWFO_NEEDDISPATCH,
        )
        .map_err(|_| "desktop")?;
    browser(dispatch)?
        .QueryActiveShellView()
        .map_err(|_| "desktop_view")
}
unsafe fn explorer(shell: &IShellWindows, origin: Source) -> Result<IShellView> {
    let count = shell.Count().map_err(|_| "window_count")?;
    if !(1..=256).contains(&count) {
        return Err("window_limit");
    }
    let mut candidates = Vec::new();
    for i in 0..count {
        let dispatch = shell.Item(&number(i)).map_err(|_| "shell_item")?;
        let web: IWebBrowser2 = dispatch.cast().map_err(|_| "web_browser")?;
        let top = HWND(web.HWND().map_err(|_| "window")?.0 as _);
        if top != origin.top {
            continue;
        }
        let value = browser(dispatch)?;
        let tab = value.GetWindow().map_err(|_| "tab_window")?;
        candidates.push(Candidate { top, tab, value });
    }
    if shell.Count().ok() != Some(count) {
        return Err("window_set_changed");
    }
    match_tab(origin, candidates)?
        .QueryActiveShellView()
        .map_err(|_| "explorer_view")
}

unsafe fn path(item: IShellItem) -> Result<PathBuf> {
    let flags = item
        .GetAttributes(SFGAO_FILESYSTEM | SFGAO_FOLDER | SFGAO_LINK)
        .map_err(|_| "attributes")?;
    if flags != SFGAO_FILESYSTEM {
        return Err("not_plain_file");
    }
    let name = item
        .GetDisplayName(SIGDN_FILESYSPATH)
        .map_err(|_| "not_path")?;
    // SIGDN_FILESYSPATH returns a COM task allocation. Copy before freeing, including on invalid UTF-16.
    let value = name.to_string();
    CoTaskMemFree(Some(name.0 as _));
    local(value.map_err(|_| "invalid_unicode")?)
}

/// A path on a fixed or removable drive, never a network share.
unsafe fn local(value: String) -> Result<PathBuf> {
    let bytes = value.as_bytes();
    if bytes.len() < 4 || !bytes[0].is_ascii_alphabetic() || &bytes[1..3] != b":\\" {
        return Err("not_drive_path");
    }
    let drive = [bytes[0] as u16, 58, 92, 0];
    // Memory cards and USB sticks count as local. Network drives do not.
    if !matches!(
        GetDriveTypeW(PCWSTR(drive.as_ptr())),
        DRIVE_FIXED | DRIVE_REMOVABLE
    ) {
        return Err("not_local_drive");
    }
    Ok(value.into())
}

// The accessibility name is only a lookup key. Never build a path from it:
// hidden extensions, virtual folders and duplicate names can make it ambiguous.
unsafe fn hovered_name(view: HWND, point: POINT) -> Result<Option<Hovered>> {
    let under = WindowFromPoint(point);
    if under != view && !IsChild(view, under).as_bool() {
        return Err("outside_view");
    }
    let automation = services(|s| Ok(s.automation.clone()))?;
    let walker = automation.ControlViewWalker().map_err(|_| "walker")?;
    let mut element = automation.ElementFromPoint(point).map_err(|_| "hit_test")?;
    let mut pid = 0;
    GetWindowThreadProcessId(view, Some(&mut pid));
    for _ in 0..8 {
        if pid == 0 || element.CurrentProcessId().ok() != Some(pid as i32) {
            return Err("different_process");
        }
        let control = element.CurrentControlType().map_err(|_| "control")?;
        if control == UIA_ListItemControlTypeId || control == UIA_DataItemControlTypeId {
            let r = element.CurrentBoundingRectangle().map_err(|_| "bounds")?;
            if point.x < r.left || point.x >= r.right || point.y < r.top || point.y >= r.bottom {
                return Err("outside_item");
            }
            let label = element.CurrentName().map_err(|_| "item_label")?;
            if label.is_empty() {
                return Err("empty_label");
            }
            let label = String::from_utf16(&label).map_err(|_| "unicode")?;
            // The type column, as Explorer shows it. Tells foo.png from foo.webp
            // when extensions are hidden.
            let kind = element
                .CurrentItemType()
                .ok()
                .map(|t| t.to_string())
                .filter(|t| !t.is_empty());
            return Ok(Some(Hovered { label, kind }));
        }
        if control == UIA_ListControlTypeId || control == UIA_DataGridControlTypeId {
            return Ok(None);
        }
        element = walker.GetParentElement(&element).map_err(|_| "parent")?;
    }
    Err("no_shell_item")
}

struct Hovered {
    label: String,
    kind: Option<String>,
}

/// The file under the pointer. In a folder on disk the name is looked up
/// there directly: asking Explorer for every item, twice, is slow in a folder
/// like Downloads. Views that merge folders (the desktop, libraries, search)
/// are asked item by item.
unsafe fn resolve_hover(folder: &IFolderView2, hovered: &Hovered) -> Result<PathBuf> {
    if let Some(dir) = folder_dir(folder) {
        match pick(&dir, &hovered.label, hovered.kind.as_deref(), type_name) {
            Err("no_match") => {}
            found => return plain_file(found?),
        }
    }
    path(scan(folder, &hovered.label)?)
}

/// The folder a view shows, when it is one folder on disk.
unsafe fn folder_dir(folder: &IFolderView2) -> Option<PathBuf> {
    let item: IShellItem = folder.GetFolder().ok()?;
    let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let value = name.to_string();
    CoTaskMemFree(Some(name.0 as _));
    value.ok().map(PathBuf::from)
}

/// Shortcuts and folders are not converted, as in `path`.
unsafe fn plain_file(found: PathBuf) -> Result<PathBuf> {
    let meta = std::fs::symlink_metadata(&found).map_err(|_| "attributes")?;
    let link = found
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["lnk", "url", "pif"].contains(&e.to_ascii_lowercase().as_str()));
    if !meta.is_file() || link {
        return Err("not_plain_file");
    }
    local(
        found
            .into_os_string()
            .into_string()
            .map_err(|_| "invalid_unicode")?,
    )
}

/// Explorer shows `label`: the whole name, or the name without its extension
/// when extensions are hidden. Hidden files and the type column settle a tie.
fn pick(
    dir: &Path,
    label: &str,
    kind: Option<&str>,
    type_name: impl Fn(&Path) -> Option<String>,
) -> Result<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|_| "folder")?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let stem = Path::new(name).file_stem().and_then(|s| s.to_str());
        if name == label || stem == Some(label) {
            found.push(entry.path());
            if found.len() > 64 {
                return Err("ambiguous");
            }
        }
    }
    // The type Explorer shows tells files of one name apart, before any
    // guess that a hidden one is not the one pointed at.
    if let Some(kind) = kind {
        found.retain(|p| type_name(p).as_deref() == Some(kind));
    }
    if found.len() > 1 {
        let shown = |p: &PathBuf| {
            std::fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & 0x6 == 0)
        };
        if found.iter().any(shown) {
            found.retain(shown);
        }
    }
    only(found)
}

/// The type Explorer shows for a file, such as "PNG File".
fn type_name(path: &Path) -> Option<String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut info = SHFILEINFOW::default();
    // SAFETY: a terminated path and a buffer of the size given.
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME,
        )
    };
    if ok == 0 {
        return None;
    }
    let len = info.szTypeName.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16(&info.szTypeName[..len]).ok()
}

unsafe fn scan(folder: &IFolderView2, label: &str) -> Result<IShellItem> {
    let count = folder.ItemCount(SVGIO_ALLVIEW).map_err(|_| "item_count")?;
    if !(1..=4096).contains(&count) {
        return Err("view_limit");
    }
    let items: IShellItemArray = folder.Items(SVGIO_ALLVIEW).map_err(|_| "view_items")?;
    if items.GetCount().ok() != Some(count as u32) {
        return Err("view_changed");
    }
    let mut found = None;
    for i in 0..count as u32 {
        let item = items.GetItemAt(i).map_err(|_| "item")?;
        let text = item
            .GetDisplayName(SIGDN_NORMALDISPLAY)
            .map_err(|_| "display_name")?;
        let name = text.to_string();
        CoTaskMemFree(Some(text.0 as _));
        if name.map_err(|_| "unicode")? == label {
            if found.is_some() {
                return Err("ambiguous");
            }
            found = Some(item);
        }
    }
    found.ok_or("no_match")
}

fn targets(hit: Option<PathBuf>, selected: Vec<PathBuf>) -> Vec<PathBuf> {
    match hit {
        Some(path) if !selected.contains(&path) => vec![path],
        _ => selected,
    }
}

fn read(origin: Source, point: POINT) -> Result<Snapshot> {
    // SAFETY: capture owns this thread’s STA until both reads and all COM drops finish.
    // Handles from other processes are only passed back to Win32 for identity checks.
    unsafe {
        let shell = services(|s| Ok(s.shell.clone()))?;
        let active = if origin.tab.is_some() {
            explorer(&shell, origin)?
        } else {
            desktop(&shell)?
        };
        let view = active.GetWindow().map_err(|_| "view")?;
        let owner = origin.tab.unwrap_or(origin.top);
        if !IsWindowVisible(view).as_bool()
            || GetAncestor(view, GA_ROOT) != origin.top
            || !IsChild(owner, view).as_bool()
        {
            return Err("view_not_focused");
        }
        let folder: IFolderView2 = active.cast().map_err(|_| "folder_view")?;
        if source(point)? != origin {
            return Err("source_changed");
        }
        let hit = hovered_name(view, point)?
            .map(|hovered| resolve_hover(&folder, &hovered))
            .transpose()?;
        if hit.is_none() && !(origin.focus == view || IsChild(view, origin.focus).as_bool()) {
            // Two cases the log tells apart: Explorer was not in front, or it
            // was but its file list was not focused.
            return Err(if origin.focus.is_invalid() {
                "not_on_item_explorer_behind"
            } else {
                "no_focused_selection"
            });
        }
        let count = folder
            .ItemCount(SVGIO_SELECTION)
            .map_err(|_| "selection_count")?;
        if count == 0 {
            return Ok(Snapshot {
                view,
                paths: hit.clone().into_iter().collect(),
                hit,
            });
        }
        if !(1..=512).contains(&count) {
            // A click on empty space was not about these files.
            return Err(if hit.is_some() {
                "selection_limit"
            } else {
                "selection_limit_not_on_item"
            });
        }
        let selected = folder.GetSelection(false).map_err(|_| "selection")?;
        if selected.GetCount().ok() != Some(count as u32) {
            return Err("selection_count_changed");
        }
        let mut paths = Vec::new();
        let mut unsupported = false;
        for index in 0..count as u32 {
            match path(selected.GetItemAt(index).map_err(|_| "selection_item")?) {
                Ok(p) => paths.push(p),
                Err("not_plain_file" | "not_local_drive" | "not_drive_path") => unsupported = true,
                Err(e) => return Err(e),
            }
        }
        if unsupported && hit.as_ref().is_none_or(|p| paths.contains(p)) {
            return Err("unsupported_selection");
        }
        Ok(Snapshot {
            view,
            paths: targets(hit.clone(), paths),
            hit,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointed_file_is_found_by_name_and_type() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["foo.png", "foo.webp", "bar.jpg", "baz.tar.gz", "one.txt"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        std::fs::create_dir(dir.path().join("bar")).unwrap();
        let kind = |p: &Path| {
            Some(match p.extension().and_then(|e| e.to_str()) {
                None => "File folder".to_string(),
                Some(e) => format!("{} File", e.to_uppercase()),
            })
        };
        let at = |n: &str| dir.path().join(n);
        // Extensions shown: the whole name.
        assert_eq!(pick(dir.path(), "foo.png", None, kind), Ok(at("foo.png")));
        assert_eq!(pick(dir.path(), "one.txt", None, kind), Ok(at("one.txt")));
        // Hidden: the stem, settled by the type column.
        assert_eq!(pick(dir.path(), "foo", None, kind), Err("ambiguous"));
        assert_eq!(
            pick(dir.path(), "foo", Some("WEBP File"), kind),
            Ok(at("foo.webp"))
        );
        assert_eq!(
            pick(dir.path(), "bar", Some("JPG File"), kind),
            Ok(at("bar.jpg"))
        );
        assert_eq!(
            pick(dir.path(), "bar", Some("File folder"), kind),
            Ok(at("bar"))
        );
        assert_eq!(
            pick(dir.path(), "baz.tar", Some("GZ File"), kind),
            Ok(at("baz.tar.gz"))
        );
        // Not in this folder: the caller asks Explorer instead.
        assert_eq!(pick(dir.path(), "elsewhere", None, kind), Err("no_match"));
        assert_eq!(
            pick(dir.path(), "foo", Some("GIF File"), kind),
            Err("no_match")
        );
    }

    #[test]
    fn pointer_takes_priority_unless_part_of_the_selection() {
        let group = vec![PathBuf::from("first.png"), PathBuf::from("second.jpg")];
        assert_eq!(targets(None, group.clone()), group);
        assert_eq!(targets(Some(group[1].clone()), group.clone()), group);
        for previous in [vec![], group] {
            assert_eq!(
                targets(Some("third.pdf".into()), previous),
                [PathBuf::from("third.pdf")]
            );
        }
    }

    fn hwnd(id: usize) -> HWND {
        HWND(id as _)
    }
    fn origin() -> Source {
        Source {
            top: hwnd(1),
            focus: hwnd(7),
            tab: Some(hwnd(2)),
        }
    }
    fn candidate(top: usize, tab: usize, value: &str) -> Candidate<&str> {
        Candidate {
            top: hwnd(top),
            tab: hwnd(tab),
            value,
        }
    }
    fn sample(paths: &[&str]) -> Snapshot {
        Snapshot {
            view: hwnd(9),
            paths: paths.iter().map(PathBuf::from).collect(),
            hit: None,
        }
    }

    #[test]
    fn both_tabs_same_basename_different_paths() {
        for (tab, side) in [(2, "left"), (3, "right")] {
            let mut source = origin();
            source.tab = Some(hwnd(tab));
            let result = stable_selection(
                || Ok(source),
                |s| {
                    let entry = match_tab(
                        s,
                        vec![
                            candidate(5, 2, "other"),
                            candidate(1, 3, "right"),
                            candidate(1, 2, "left"),
                        ],
                    )?;
                    Ok(Snapshot {
                        view: hwnd(9),
                        paths: vec![PathBuf::from(entry).join("same.svg")],
                        hit: None,
                    })
                },
            )
            .unwrap();
            assert_eq!(result.paths, [PathBuf::from(side).join("same.svg")]);
        }
    }
    #[test]
    fn no_visible_tab_and_two_visible_tabs_rejected() {
        assert_eq!(only::<usize>([]), Err("no_match"));
        assert_eq!(only([2, 3]), Err("ambiguous"));
    }
    #[test]
    fn no_fallback_to_background() {
        assert_eq!(
            match_tab(
                origin(),
                vec![candidate(1, 3, "inactive"), candidate(4, 2, "other")]
            ),
            Err("no_match")
        );
    }
    #[test]
    fn duplicate_match_rejected() {
        assert_eq!(
            match_tab(origin(), vec![candidate(1, 2, "a"), candidate(1, 2, "b")]),
            Err("ambiguous")
        );
    }
    #[test]
    fn empty_active_tab_stays_empty() {
        let result = stable_selection(
            || Ok(origin()),
            |s| {
                let item = match_tab(s, vec![candidate(1, 3, "inactive"), candidate(1, 2, "")])?;
                Ok(sample(if item.is_empty() { &[] } else { &["inactive"] }))
            },
        );
        assert_eq!(result.err(), Some("empty"));
    }
    #[test]
    fn stable_desktop_multi_select() {
        let desktop = Source {
            tab: None,
            ..origin()
        };
        let result = stable_selection(
            || Ok(desktop),
            |s| {
                assert!(s.tab.is_none());
                Ok(sample(&["a.png", "b.png"]))
            },
        );
        assert_eq!(result.unwrap().paths.len(), 2);
    }
    #[test]
    fn changes_during_either_read_rejected() {
        for changed in [
            Source {
                tab: Some(hwnd(3)),
                ..origin()
            },
            Source {
                top: hwnd(4),
                ..origin()
            },
            Source {
                focus: hwnd(8),
                ..origin()
            },
            Source {
                tab: None,
                ..origin()
            },
        ] {
            for sequence in [[origin(), changed, origin()], [origin(), origin(), changed]] {
                let mut sources = sequence.into_iter();
                let result =
                    stable_selection(|| Ok(sources.next().unwrap()), |_| Ok(sample(&["a"])));
                assert_eq!(result.err(), Some("source_changed"));
            }
        }
    }
    #[test]
    fn same_count_replacement_rejected() {
        let mut values = [sample(&["a"]), sample(&["b"])].into_iter();
        let result = stable_selection(|| Ok(origin()), |_| Ok(values.next().unwrap()));
        assert_eq!(result.err(), Some("selection_changed"));
    }
    #[test]
    fn view_replacement_rejected() {
        let mut values = [
            sample(&["a"]),
            Snapshot {
                view: hwnd(11),
                ..sample(&["a"])
            },
        ]
        .into_iter();
        let result = stable_selection(|| Ok(origin()), |_| Ok(values.next().unwrap()));
        assert_eq!(result.err(), Some("selection_changed"));
    }
    #[test]
    fn failure_on_second_read_rejects_all() {
        let mut values = [Ok(sample(&["a", "b"])), Err("selection_item")].into_iter();
        assert_eq!(
            stable_selection(|| Ok(origin()), |_| values.next().unwrap()).err(),
            Some("selection_item")
        );
    }
}
