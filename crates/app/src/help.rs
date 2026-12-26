use crate::keymap::split;
use crate::settings::{
    ClickDoes, DoubleClickDoes, EnterDoes, HotkeyAgain, Look, OpenAt, OpenOn, Theme,
};

/// Where the settings screen and the command list show an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    Clips,
    Finding,
    Moving,
    Groups,
    Pasting,
    TextTools,
    Editing,
    Recording,
    History,
    Privacy,
    Window,
    Hotkeys,
    Scripts,
    Transfer,
    Sync,
    System,
    CommandLine,
}

impl Area {
    pub fn label(self) -> &'static str {
        match self {
            Area::Clips => "Clips",
            Area::Finding => "Finding clips",
            Area::Moving => "Moving around",
            Area::Groups => "Groups",
            Area::Pasting => "Pasting",
            Area::TextTools => "Text tools",
            Area::Editing => "Editing and looking closer",
            Area::Recording => "What is recorded",
            Area::History => "History and disk space",
            Area::Privacy => "Privacy",
            Area::Window => "Window",
            Area::Hotkeys => "Hotkeys",
            Area::Scripts => "Scripts",
            Area::Transfer => "Import, export and backup",
            Area::Sync => "Sync",
            Area::System => "System",
            Area::CommandLine => "Command line",
        }
    }
}

/// How a setting is changed. `None` stands for a command that has nothing to set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    None,
    Switch,
    /// With `zero_means_none`, 0 is allowed below `min` and turns the limit off.
    Number {
        min: u32,
        max: u32,
        zero_means_none: bool,
    },
    Choice(&'static [&'static str]),
    Text,
    /// A value with several parts: a list, or a table with a fixed set of names.
    List,
    Key,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cost {
    /// Nothing worth a warning.
    None,
    NotMeasured,
    /// Quoted from docs/performance.md, with the kind of machine.
    Measured(&'static str),
}

/// What people read about a command or a setting on hover, on focus and in a screen reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    /// Never changes once released: the settings file, hotkeys and translations refer to it.
    pub id: &'static str,
    pub area: Area,
    pub label: &'static str,
    pub text: &'static str,
    pub control: Control,
    pub cost: Cost,
}

impl Entry {
    const fn not_measured(self) -> Entry {
        Entry {
            cost: Cost::NotMeasured,
            ..self
        }
    }
}

const fn command(area: Area, id: &'static str, label: &'static str, text: &'static str) -> Entry {
    setting(area, id, label, text, Control::None)
}

const fn setting(
    area: Area,
    id: &'static str,
    label: &'static str,
    text: &'static str,
    control: Control,
) -> Entry {
    Entry {
        id,
        area,
        label,
        text,
        control,
        cost: Cost::None,
    }
}

pub fn entry(id: &str) -> Option<&'static Entry> {
    ALL.iter().find(|e| e.id == id)
}

/// What a later version brings. Nothing a person can see names these or leads to them, and the
/// settings among them do nothing, also when the settings file has them on. To offer one, take its
/// id out of this list.
const LATER: &[&str] = &[
    "buffer-copy",
    "buffer-paste",
    "encrypted-database",
    "change-password",
    "scripts",
    "script-log",
    "run-script",
    "outside-programs",
    "programs",
    "sync",
    "pair",
    "unpair",
    "send-to",
    "peer-send",
    "peer-receive",
    "sync-every-copy",
    "never-send-apps",
    "command-line",
    "cli-pause",
    "cli-resume",
    "cli-list",
    "cli-print",
    "cli-search",
    "cli-copy",
    "cli-paste",
    "cli-add",
    "cli-export",
    "cli-import",
    "cli-backup",
    "cli-compact",
];

/// Also for an id with something behind a colon.
pub fn is_later(id: &str) -> bool {
    LATER.contains(&split(id).0)
}

/// Everything that this version has.
pub fn offered() -> impl Iterator<Item = &'static Entry> + Clone {
    ALL.iter().filter(|entry| !is_later(entry.id))
}

// No useful upper bound, but number fields in the interface are signed 32-bit.
pub(crate) const NO_LIMIT: u32 = i32::MAX as u32;

pub const ALL: &[Entry] = &[
    command(Area::Clips, "paste", "Paste", "Pastes the selected clips into the app you came from, with their formatting."),
    command(Area::Clips, "paste-plain", "Paste as plain text", "Pastes only the text, without fonts, colours or links. For copied files it pastes their paths."),
    command(Area::Clips, "paste-enter", "Paste and press Enter", "Pastes the clip and then presses Enter. That can send a message or run a command in a terminal."),
    command(Area::Clips, "paste-row", "Paste by number", "Pastes one of the first nine clips on screen. Their numbers show while you hold Ctrl (Cmd on macOS)."),
    command(Area::Clips, "copy-only", "Copy without pasting", "Puts the clip on the system clipboard and leaves the other app alone."),
    command(Area::Clips, "delete", "Delete", "Removes the selected clips. You can undo this for 10 minutes or until Hoardling quits, then they are gone for good."),
    command(Area::Clips, "undo-delete", "Undo delete", "Brings back what was deleted last, for 10 minutes or until Hoardling quits."),
    command(Area::Clips, "forget-deleted", "Forget deleted clips now", "Removes deleted clips from the history file at once, and they cannot be brought back. Backups and exports made earlier still hold them."),
    command(Area::Clips, "clear-history", "Clear history", "Deletes everything except clips that are kept, pinned, in a group or have a hotkey. You can undo it for 10 minutes or until Hoardling quits."),
    command(Area::Clips, "keep", "Keep", "Protects a clip from the history limits and from clearing, but not from an expiry time or “Wipe after one paste”. Use it again to remove the mark."),
    command(Area::Clips, "pin-top", "Pin to the top", "Holds the clip at the top of the list, where the history limits and clearing leave it."),
    command(Area::Clips, "pin-bottom", "Pin to the bottom", "Holds the clip at the bottom of the list, where the history limits and clearing leave it."),
    command(Area::Clips, "unpin", "Unpin", "Puts a pinned clip back among the others. It can expire again unless something else protects it."),
    command(Area::Clips, "set-title", "Set a title", "Gives the clip a name of your own. The list shows the title in place of the text, and search finds both."),
    command(Area::Clips, "clip-hotkey", "Set a hotkey for this clip", "Pastes this clip from any app with a key of your choice. The history limits and clearing leave a clip with a hotkey alone."),
    command(Area::Clips, "set-expiry", "Expire at a set time", "Removes this clip after the time you pick, even if it is kept, pinned or in a group. It cannot be undone afterwards."),
    command(Area::Clips, "wipe-after-paste", "Wipe after one paste", "Removes the clip from the history for good once Hoardling has pasted it. It stays on the system clipboard until something else is copied or the clipboard is cleared."),
    command(Area::Clips, "make-template", "Use as a template", "Fills in placeholders such as the date when you paste this clip, and pastes only its text. The stored clip stays as it is."),
    command(Area::Clips, "restore-original", "Bring back the original", "Replaces cleaned text with the copy as it was, with all its formats. If several copies became the same text, that is the last one."),
    command(Area::Clips, "save-image", "Save image as a file", "Writes the picture to a PNG file you choose."),
    command(Area::Clips, "open-folder", "Open the folder", "Shows a copied file in Explorer or Finder."),
    command(Area::Finding, "search", "Search", "Finds clips by their text and title. * stands for any text and ? for one character, and /pattern/ is a regular expression."),
    command(Area::Finding, "filter-kind", "Filter by kind", "kind:image shows only images; kind:text, kind:files and kind:other work the same way."),
    command(Area::Finding, "filter-app", "Filter by app", "app:firefox shows only clips copied from that app."),
    command(Area::Finding, "filter-group", "Filter by group", "in:work shows the clips in that group and the groups inside it."),
    command(Area::Finding, "filter-date", "Filter by date and time", "since:3d and until:2026-12-01 limit when a clip was last used. A time can follow the date, as in 2026-12-01T14:30."),
    command(Area::Finding, "filter-window", "Filter by window title", "window:invoice finds clips by the window they came from. It works only for clips copied while titles were being recorded."),
    command(Area::Finding, "filter-page", "Filter by web address", "page:example.com finds clips by the web page they came from. It works only for clips copied while addresses were being recorded."),
    command(Area::Finding, "show-kept", "Show kept clips only", "Hides everything that is not kept or pinned. Same as typing is:kept."),
    command(Area::Finding, "show-in-history", "Show in history", "Clears the search but keeps this clip selected, so you can see what you copied just before and after it."),
    command(Area::Finding, "clear", "Clear search or close", "Clears the search field. When it is already empty, it closes the window."),
    command(Area::Finding, "commands", "Commands", "Lists everything Hoardling can do. Type > in the search field."),
    command(Area::Moving, "up", "Previous clip", "Moves the selection up by one."),
    command(Area::Moving, "down", "Next clip", "Moves the selection down by one."),
    command(Area::Moving, "page-up", "One page up", "Moves the selection up by a screenful."),
    command(Area::Moving, "page-down", "One page down", "Moves the selection down by a screenful."),
    command(Area::Moving, "first", "First clip", "Selects the first clip in the list."),
    command(Area::Moving, "last", "Last clip", "Selects the last clip in the list."),
    command(Area::Moving, "extend-up", "Select up", "Stretches the selection to the clip above."),
    command(Area::Moving, "extend-down", "Select down", "Stretches the selection to the clip below."),
    command(Area::Moving, "select-more", "Select several", "Adds clips to the selection, so that you can paste, move or delete them together."),
    command(Area::Moving, "preview", "Large preview", "Shows the selected clip across the whole window. Use it again to go back.").not_measured(),
    command(Area::Moving, "scroll-up", "Scroll the preview up", "Shows earlier lines of the clip in the preview."),
    command(Area::Moving, "scroll-down", "Scroll the preview down", "Shows further lines of the clip in the preview."),
    command(Area::Moving, "scroll-page-up", "Preview one page up", "Scrolls the preview up by a screenful."),
    command(Area::Moving, "scroll-page-down", "Preview one page down", "Scrolls the preview down by a screenful."),
    command(Area::Groups, "open-group", "Open a group", "Shows only the clips in that group."),
    command(Area::Groups, "new-group", "New group", "Makes a group. Groups can hold other groups."),
    command(Area::Groups, "rename-group", "Rename group", "Changes the name. The clips in it stay where they are."),
    command(Area::Groups, "move-group", "Move group", "Puts a group inside another one, or back at the top level."),
    command(Area::Groups, "delete-group", "Delete group", "Removes the group and the groups inside it, and asks if their clips should be deleted too. If not, the clips stay and are marked Keep, and the groups cannot be brought back."),
    command(Area::Groups, "move-to-group", "Move to a group", "Takes the selected clips out of their group and puts them in another. The history limits and clearing leave grouped clips alone."),
    command(Area::Groups, "leave-group", "Take out of the group", "Puts the selected clips back in the history, where they can expire again."),
    setting(Area::Groups, "active-group", "Group for new clips", "Everything you copy goes into this group until you turn it off. The history limits do not remove grouped clips, so the history keeps growing.", Control::List),
    command(Area::Groups, "group-hotkey", "Set a hotkey for this group", "Opens the window on this group from any app."),
    command(Area::Pasting, "paste-joined", "Paste joined", "Pastes the selected clips as one text, in the order you picked them, with a separator you choose. Clips without text are left out."),
    setting(Area::Pasting, "paste-separator", "Separator for joined clips", "What goes between clips when they are pasted as one text: a new line, a tab, a comma or your own text.", Control::Text),
    command(Area::Pasting, "paste-in-turn", "Paste one after another", "Lines up the selected clips. Each press of the key for “Paste the next clip” then pastes one of them."),
    command(Area::Pasting, "paste-next", "Paste the next clip", "Pastes the next clip in the line, in its own format, and says when the line is finished."),
    command(Area::Pasting, "type-out", "Type the clip", "Types the text as keystrokes where pasting is refused, and Esc or another window stops it. It asks first if the text is long or has line breaks, which press Enter."),
    setting(Area::Pasting, "type-delay", "Pause between typed keys", "A longer pause helps slow remote consoles that lose letters.", Control::Number { min: 0, max: 1000, zero_means_none: false }),
    command(Area::Pasting, "paste-paths", "Paste file paths", "Pastes the full paths of copied files as text, one per line."),
    command(Area::Pasting, "paste-names", "Paste file names", "Pastes only the names of copied files as text, one per line."),
    setting(Area::Pasting, "plain-by-default", "Paste as plain text by default", "Swaps the two paste keys for text, so that the normal one pastes without formatting.", Control::Switch),
    setting(Area::Pasting, "paste-moves-up", "Move a pasted clip to the top", "When this is off, pasting leaves the order of the list alone.", Control::Switch),
    setting(Area::Pasting, "paste-delay", "Wait before pasting", "Extra time before pasting or typing, and again before Enter or a second paste, for an app that is slow to come back to the front. Raise it if pastes go missing.", Control::Number { min: 0, max: 5000, zero_means_none: false }),
    setting(Area::Pasting, "app-keystrokes", "Copy and paste keys per app", "Uses other keys in the apps you list, for example Shift+Insert in a terminal. A few terminals get the right keys without being listed.", Control::List),
    command(Area::Pasting, "buffer-copy", "Copy to buffer 1, 2 or 3", "Puts what you selected into one of three spare clipboards, where it stays until you copy to that buffer again, also after a restart or clearing the history. The system clipboard keeps what it had, but on a Mac your other devices can no longer paste it."),
    command(Area::Pasting, "buffer-paste", "Paste from buffer 1, 2 or 3", "Pastes what that buffer holds. Afterwards the system clipboard holds it too."),
    command(Area::TextTools, "text-upper", "UPPER CASE", "Makes every letter a capital."),
    command(Area::TextTools, "text-lower", "lower case", "Makes every letter small."),
    command(Area::TextTools, "text-title", "Title Case", "Starts every word with a capital and makes the rest small."),
    command(Area::TextTools, "text-sentence", "Sentence case", "Starts the text, every line and every sentence with a capital and leaves the other letters alone. A sentence ends at a full stop, question mark or exclamation mark with a space after it."),
    command(Area::TextTools, "text-camel", "camelCase", "Joins the words of each line without punctuation, the first in small letters and each later one with a capital."),
    command(Area::TextTools, "text-snake", "snake_case", "Makes the words of each line small and joins them with underscores, dropping punctuation."),
    command(Area::TextTools, "text-kebab", "kebab-case", "Makes the words of each line small and joins them with hyphens, dropping punctuation."),
    command(Area::TextTools, "text-invert", "Invert case", "Swaps capital and small letters."),
    command(Area::TextTools, "text-trim", "Trim", "Removes spaces and empty lines at the start and end of the text."),
    command(Area::TextTools, "text-trim-lines", "Trim each line", "Removes spaces at the start and end of every line."),
    command(Area::TextTools, "text-collapse-spaces", "Single spaces", "Turns runs of spaces and tabs after the indentation of each line into one space."),
    command(Area::TextTools, "text-join-lines", "Join lines", "Puts all lines on one line, with a space where each break or group of empty lines was."),
    command(Area::TextTools, "text-join-wrapped", "Join wrapped lines", "Joins lines that were broken inside a paragraph, and keeps empty lines, list items, headings and table rows on their own lines. A word broken after a hyphen is put back together and keeps the hyphen."),
    command(Area::TextTools, "text-one-break", "Remove empty lines", "Leaves exactly one line break between lines of text."),
    command(Area::TextTools, "text-two-breaks", "One empty line between", "Leaves exactly one empty line between lines of text."),
    command(Area::TextTools, "text-slug", "Slug", "Turns each line into small letters and digits of any alphabet, joined with hyphens, as in web addresses. Latin letters lose their accents."),
    command(Area::TextTools, "text-ascii", "ASCII only", "Removes accents, makes quotes and dashes plain and removes what has no plain form, such as Hebrew, Cyrillic and emoji. If a line would lose all its letters, nothing changes and you are told which line."),
    command(Area::TextTools, "text-forward-slashes", "Forward slashes", "Turns every \\ into /."),
    command(Area::TextTools, "text-back-slashes", "Backslashes", "Turns every / into \\."),
    command(Area::TextTools, "text-posix-path", "Windows path to POSIX", "Turns Windows paths, one per line, into forward-slash form, with C:\\work written as /mnt/c/work as in Linux on Windows (WSL). If a path is unclear, you are told where and nothing changes."),
    command(Area::TextTools, "text-windows-path", "POSIX path to Windows", "Turns paths such as /mnt/c/work, /c/work or a file:// address, one per line, into the Windows form C:\\work. If a path is unclear, you are told where and nothing changes."),
    command(Area::TextTools, "text-pretty-json", "Format JSON", "Indents JSON so that it can be read. Text that is not valid JSON is left alone and you are told where it goes wrong, and a result above 64 MB is refused."),
    command(Area::TextTools, "text-minify-json", "Compact JSON", "Removes the spaces and line breaks JSON does not need."),
    command(Area::TextTools, "text-sort-lines", "Sort lines", "Sorts the lines character by character without regard to capitals, so item10 comes before item2 and accented letters come after z."),
    command(Area::TextTools, "text-unique-lines", "Remove duplicate lines", "Keeps the first of each repeated line; lines must match exactly, including capitals and spaces."),
    command(Area::TextTools, "text-base64-encode", "Encode as base64", "Turns the text into base64. This hides nothing: anyone can turn it back."),
    command(Area::TextTools, "text-base64-decode", "Decode base64", "Turns base64 back into text, or tells you that it is not valid base64 or does not hold text."),
    command(Area::TextTools, "text-url-encode", "Encode for a web address", "Encodes the text so that it can be one value inside a web address, with signs such as a slash or an ampersand encoded too."),
    command(Area::TextTools, "text-url-decode", "Decode a web address", "Turns codes such as %20 back into characters; a + stays a +."),
    command(Area::TextTools, "text-strip-trackers", "Remove trackers from links", "Pastes the text without known tracking parameters such as utm_source in its links. The clip is not changed, and formatting is not pasted."),
    command(Area::TextTools, "text-split-lines", "Split into lines", "Makes a separate clip of every line that holds more than spaces. If that would be more than 1,000 clips, nothing is made."),
    command(Area::TextTools, "text-split-pattern", "Split by a pattern", "Cuts the text where a regular expression matches, drops the matched text and makes a clip of each part that is not blank. If that would be more than 1,000 clips, nothing is made."),
    setting(Area::TextTools, "text-chain", "Several steps in one", "Runs text tools one after another, in an order you save under a name. If one of them fails, it is named and nothing changes.", Control::List),
    command(Area::TextTools, "insert-guid", "Paste a GUID", "Pastes a new random identifier."),
    command(Area::TextTools, "insert-timestamp", "Paste the date and time", "Pastes the current date and time in the format you chose."),
    setting(Area::TextTools, "timestamp-format", "Date and time format", "How the date and time are written when you paste them. YYYY, MM, DD, HH, mm and ss stand for the year, month, day, hour, minute and second.", Control::Text),
    command(Area::Editing, "edit", "Edit", "Opens the clip's text in the built-in editor. Saving keeps only plain text, and the old formatting cannot be brought back."),
    command(Area::Editing, "edit-outside", "Edit in another program", "Opens a text or picture in another program and takes over what you save there. A readable copy sits in a temporary file until you finish.").not_measured(),
    setting(Area::Editing, "outside-editor", "Program for editing", "The program that “Edit in another program” starts, one for text and one for images.", Control::List),
    command(Area::Editing, "find-replace", "Find and replace", "Finds text in the editor and replaces one match or all of them."),
    command(Area::Editing, "compare", "Compare two clips", "Shows which lines were added and removed between two selected clips."),
    command(Area::Editing, "show-source", "Show HTML source", "Shows the HTML behind a formatted clip in place of its text."),
    setting(Area::Editing, "fixed-width", "Fixed-width text", "Shows text in a font in which every letter is equally wide, so that columns line up.", Control::Switch),
    command(Area::Editing, "qr-code", "Show as a QR code", "Draws the text as a code that a phone can scan, if it is not too long. Nothing is sent anywhere."),
    command(Area::Editing, "counts", "Counts", "Shows the number of characters, words, lines and bytes."),
    command(Area::Editing, "read-image", "Read text in this image", "Finds the words in a picture and makes them a new clip. Everything happens on this computer."),
    command(Area::Recording, "pause", "Pause recording", "Stops saving what you copy until you turn it back on. Copying and pasting in other apps still works."),
    command(Area::Recording, "skip-next", "Skip the next copy", "Leaves out the next thing you copy, if you copy it within a minute, and then records again."),
    setting(Area::Recording, "skip-apps", "Apps to leave out", "Nothing copied from these apps is saved. Give a name or a full path, with * for any letters.", Control::List),
    setting(Area::Recording, "only-apps", "Only these apps", "Saves copies from these apps and no others. Leave it empty to record all apps.", Control::List),
    setting(Area::Recording, "skip-windows", "Windows to leave out", "Saves nothing copied while the window title matches, without storing the title for this. On macOS it needs the Accessibility permission.", Control::List).not_measured(),
    setting(Area::Recording, "skip-pages", "Web pages to leave out", "Saves nothing copied from matching addresses. It works when the browser says which page a copy came from.", Control::List),
    setting(Area::Recording, "skip-patterns", "Text to leave out", "Saves nothing whose text matches these regular expressions (search patterns), for example card numbers. Only the first 256 KB of plain text are checked, not formatted versions that come with it.", Control::List).not_measured(),
    command(Area::Recording, "rule-test", "Test the rules", "Shows what the rules would do with the selected clip and which part of it matched."),
    setting(Area::Recording, "app-formats", "Formats kept per app", "For the apps you list, saves only the formats you choose, such as text without RTF, and does not even read the others. The first rule that fits an app is used, and a new one stands last.", Control::List),
    setting(Area::Recording, "record-origin", "Record window titles and page addresses", "Stores the window title and web address with each clip, so that you can search for them. They can hold private text, and stay until the clip is gone.", Control::Switch).not_measured(),
    setting(Area::Recording, "file-rules", "File clips into groups", "Puts new clips that match an app or a pattern into a group, where the history limits and clearing leave them alone. The first rule that fits a clip is used, and a new one stands last.", Control::List),
    setting(Area::Recording, "clean-links", "Remove trackers on copy", "Removes known tracking parameters from links in the plain text Hoardling saves, and keeps the copy as it was with the clip. A normal paste in other apps changes only if “Use cleaned text everywhere” is on.", Control::Switch).not_measured(),
    setting(Area::Recording, "clean-empty-lines", "Remove empty lines on copy", "Removes empty lines from the text Hoardling saves, which then loses its formatting. The copy as it was is kept with the clip.", Control::Switch).not_measured(),
    setting(Area::Recording, "clean-line-ends", "Trim line ends on copy", "Removes spaces at the end of every line in the text Hoardling saves, which then loses its formatting. The copy as it was is kept with the clip.", Control::Switch).not_measured(),
    setting(Area::Recording, "clean-replace", "Replace text on copy", "Runs your search and replace patterns, for all apps or one, on the text Hoardling saves, which then loses its formatting. The copy as it was is kept with the clip.", Control::List).not_measured(),
    setting(Area::Recording, "clean-clipboard", "Use cleaned text everywhere", "Also puts the cleaned text on the system clipboard, so that a normal paste uses it. Formatting is lost.", Control::Switch),
    setting(Area::History, "max-clips", "Number of clips", "Deletes the oldest clips above this number for good, and counts only those that can go. Kept, pinned and grouped clips and clips with a hotkey stay.", Control::Number { min: 1, max: NO_LIMIT, zero_means_none: true }).not_measured(),
    setting(Area::History, "max-age-days", "Keep history for", "Deletes clips that were not used for this many days, for good. Kept, pinned and grouped clips and clips with a hotkey stay.", Control::Number { min: 1, max: NO_LIMIT, zero_means_none: true }),
    setting(Area::History, "max-history-mb", "Size of the history", "Deletes the oldest clips above this amount of data for good, and counts only those that can go. Kept, pinned and grouped clips and clips with a hotkey stay.", Control::Number { min: 1, max: NO_LIMIT, zero_means_none: true }),
    setting(Area::History, "kind-limits", "Limits by kind", "Deletes images, files or other clips for good after their own number of days, which counts instead of “Keep history for”. Kept, pinned and grouped clips and clips with a hotkey stay.", Control::List).not_measured(),
    setting(Area::History, "max-clip-mb", "Maximum clip size", "Copies above this size are not saved. You are told when that happens.", Control::Number { min: 1, max: NO_LIMIT, zero_means_none: false }).not_measured(),
    setting(Area::History, "clear-on-quit", "Clear history when quitting", "Deletes the history for good when Hoardling closes, unless it is locked. Kept, pinned and grouped clips and clips with a hotkey stay.", Control::Switch),
    command(Area::History, "history-size", "Size on disk", "Shows where the history is stored, how large it is and which clips take the most space."),
    command(Area::History, "compact", "Compact the history file", "Gives the space of deleted clips back to the disk. This can take a while with a large history.").not_measured(),
    setting(Area::History, "kept-first", "Kept clips first", "Lists every kept clip at the top, not only the pinned ones.", Control::Switch),
    setting(Area::Privacy, "private-copies", "Leave out private copies", "Skips copies that a password manager or browser marks as private, which not all of them do. This is always on.", Control::Switch),
    setting(Area::Privacy, "hide-text", "Hide clip text", "Shows titles or only the first few characters in the list and the preview. Useful when you share your screen.", Control::Switch),
    setting(Area::Privacy, "clear-clipboard-after", "Clear the system clipboard", "Empties the system clipboard some seconds after a copy or paste, unless something else was copied since. It does nothing while recording is paused, and the history is not touched.", Control::Number { min: 1, max: 3600, zero_means_none: true }),
    setting(Area::Privacy, "encrypted-database", "Encrypt the history", "Protects the history file with a password, asked for at start unless your login unlocks it, and records nothing until then. If you forget the password or lose the .key file beside the history, it is gone for good; exports, earlier backups and histories that were set aside stay readable without the password.", Control::Switch).not_measured(),
    command(Area::Privacy, "change-password", "Change the password", "Sets a new password. Anyone who has the old password and an earlier copy of Hoardling's files can still open the history."),
    setting(Area::Window, "hotkey", "Hotkey for the window", "Opens Hoardling from any app.", Control::Key),
    setting(Area::Window, "hotkey-again", "Pressing the hotkey again", "Closes the window, or moves to the next clip if you choose that. Then adding Shift moves back, unless the hotkey already has Shift in it.", Control::Choice(HotkeyAgain::NAMES)),
    setting(Area::Window, "open-at", "Where the window opens", "At the text caret, at the pointer, in the middle of the screen, or where it was last. If an app does not report its caret, the pointer is used.", Control::Choice(OpenAt::NAMES)),
    setting(Area::Window, "open-on", "What is selected first", "Starts on the newest clip, or on the clip or group you used last.", Control::Choice(OpenOn::NAMES)),
    command(Area::Window, "reset-place", "Reset window size and place", "Puts the window back in the middle of this screen at its normal size."),
    setting(Area::Window, "stay-open", "Stay open", "Keeps the window open after a paste and when you click elsewhere. Esc still closes it.", Control::Switch).not_measured(),
    setting(Area::Window, "on-top", "Stay above other windows", "Keeps the window in front of other windows while it is open.", Control::Switch),
    setting(Area::Window, "enter-does", "Enter", "Choose if Enter pastes, pastes plain text, pastes and presses Enter, or only copies.", Control::Choice(EnterDoes::NAMES)),
    setting(Area::Window, "click-does", "Click", "Choose if a click selects, copies or pastes a clip.", Control::Choice(ClickDoes::NAMES)),
    setting(Area::Window, "double-click-does", "Double-click", "Choose if a double-click copies or pastes a clip.", Control::Choice(DoubleClickDoes::NAMES)),
    setting(Area::Window, "row-height", "Row height", "Sets how many lines of each clip the list shows.", Control::Number { min: 1, max: 10, zero_means_none: false }).not_measured(),
    setting(Area::Window, "preview-width", "Preview size", "Sets how much of the window the preview takes.", Control::Number { min: 20, max: 80, zero_means_none: false }),
    command(Area::Window, "image-zoom", "Zoom", "Makes an image in the preview larger or smaller.").not_measured(),
    setting(Area::Window, "look", "Look", "Changes the arrangement of the window. Commands and keys stay the same.", Control::Choice(Look::NAMES)),
    setting(Area::Window, "paper-slips", "Paper slips", "Shows the first lines of a clip as a small page in Sheet.", Control::Switch),
    setting(Area::Window, "accent", "Accent colour", "Colours the selected clip, switches and the main button. Text stays readable with every colour.", Control::Text),
    setting(Area::Window, "theme", "Light or dark", "Follows the system, or is always light or always dark.", Control::Choice(Theme::NAMES)),
    setting(Area::Window, "theme-file", "Colours from a file", "Reads colours from a file you made. Colours that would make text unreadable are refused.", Control::Text),
    setting(Area::Window, "language", "Language", "Changes the language at once. Translations have not been checked by native speakers.", Control::Text),
    command(Area::Window, "settings", "Settings", "Opens the settings."),
    setting(Area::Hotkeys, "keys", "Keys in the window", "Changes the key for any command. A key that is already in use is pointed out.", Control::List),
    setting(Area::Hotkeys, "command-hotkeys", "Hotkeys for commands", "Runs a command from any app without opening the window, for example a text tool on the newest clip.", Control::List),
    setting(Area::Hotkeys, "hotkeys-off-in", "Apps without hotkeys", "Turns Hoardling's hotkeys off while one of these apps is in front, so that a remote desktop gets the keys.", Control::List).not_measured(),
    setting(Area::Hotkeys, "win-v", "Open with Win+V", "Takes Win+V over from the Windows clipboard history, and gives it back when you turn this off (Windows only). Either change may work only after you sign in again.", Control::Switch).not_measured(),
    setting(Area::Scripts, "scripts", "Scripts", "Runs your scripts on copy, paste or request to change, name, file or skip clips, with no access to files or the network unless you let them start programs. If a script fails, the clip is kept unchanged.", Control::Switch).not_measured(),
    command(Area::Scripts, "script-log", "Script messages", "Shows errors from scripts, with the line they came from."),
    command(Area::Scripts, "run-script", "Run a script", "Runs one of your scripts on the selected clip."),
    setting(Area::Scripts, "outside-programs", "Let scripts start programs", "Lets scripts pass a clip to programs on a list you make. Such a program can do anything you can, so add only what you trust.", Control::Switch).not_measured(),
    setting(Area::Scripts, "programs", "Programs scripts may start", "The programs that scripts may start, each with a name, a path and its arguments.", Control::List),
    command(Area::Transfer, "import-ditto", "Import from Ditto", "Copies the clips, groups and dates from a Ditto database. The original is only read, and importing twice adds nothing.").not_measured(),
    command(Area::Transfer, "import-file", "Import a Hoardling file", "Adds the clips from an export or from another Hoardling history. Clips you already have are merged.").not_measured(),
    command(Area::Transfer, "export-file", "Export clips", "Writes the selected clips, or all of them, to a file that Hoardling can import. The file is not encrypted and does not keep pins, hotkeys, expiry times or “Wipe after one paste”."),
    command(Area::Transfer, "export-text", "Export as text or CSV", "Writes text clips to one text or CSV file, and images to a folder with the time in their names. The files are not encrypted."),
    command(Area::Transfer, "backup-now", "Back up now", "Writes a copy of the whole history to a file you choose.").not_measured(),
    command(Area::Transfer, "restore-backup", "Restore a backup", "Replaces the history with a backup, and keeps the history you have now beside it.").not_measured(),
    setting(Area::Transfer, "scheduled-backup", "Back up regularly", "Writes a copy of the history to a folder you choose, every day or every week, and keeps the newest few. If the history shrinks a lot, one backup from before stays as well, so if you clear it for privacy, delete the backups too.", Control::List).not_measured(),
    command(Area::Transfer, "export-settings", "Export settings", "Writes settings, keys and rules to one file. What belongs to this computer, such as folders and programs, is left out."),
    command(Area::Transfer, "import-settings", "Import settings", "Takes over settings from a file and shows what changes first. It does not turn on anything that runs programs or types by itself."),
    setting(Area::Sync, "sync", "Sync with your other computers", "Lets you send clips to computers you paired, over the local network and encrypted. While it is on, this computer listens for them, and others on the network can see the open port.", Control::Switch).not_measured(),
    command(Area::Sync, "pair", "Pair a computer", "Shows this computer's address, port and an eight-digit code, or takes the ones another computer shows. Each code allows one try."),
    command(Area::Sync, "unpair", "Forget a computer", "Stops sending to it and refuses what it sends."),
    command(Area::Sync, "send-to", "Send to a computer", "Sends the selected clips to one paired computer. Clips from the apps under “Never send from these apps”, and clips set to be wiped, stay here."),
    setting(Area::Sync, "peer-send", "What is sent", "Chooses if text, images and files are sent to that computer, and all three start on. Nothing is sent unless you ask or turn on “Send every copy”.", Control::List),
    setting(Area::Sync, "peer-receive", "What is accepted", "Chooses if text, images and files are accepted from that computer, with files off at first. Accepted files are saved on this computer, up to 2 GB in all.", Control::List),
    setting(Area::Sync, "sync-every-copy", "Send every copy", "Sends new clips to that computer as soon as you copy them, except from the apps under “Never send from these apps”. A clip is not sent later if the computer cannot be reached.", Control::Switch),
    setting(Area::Sync, "never-send-apps", "Never send from these apps", "Sync never sends clips copied from these apps to another computer; give the file name on Windows, such as KeePass.exe, and the identifier on a Mac, such as com.example.notes. If Hoardling cannot tell the app of a clip, for example because the list names a folder, the clip is not sent automatically, and sending it yourself warns you first.", Control::List),
    setting(Area::System, "autostart", "Start at login", "Starts Hoardling in the background when you sign in. No window opens.", Control::Switch),
    setting(Area::System, "tray-icon", "Show the tray icon", "When it is hidden, the hotkey still opens the window, and so does starting Hoardling again.", Control::Switch),
    setting(Area::System, "ocr", "Read text in images", "Adds a command that finds words in a picture, using the reader built into Windows or macOS. Nothing is sent.", Control::Switch).not_measured(),
    setting(Area::System, "notice-on-copy", "Show a notice on copy", "Shows a small message with the number of clips saved. It never takes the keyboard away from the app you are in.", Control::Switch).not_measured(),
    setting(Area::System, "sound-on-copy", "Play a sound on copy", "Plays a short system sound when a clip is saved.", Control::Switch).not_measured(),
    setting(Area::System, "command-line", "Command line control", "Lets commands such as hoardling list read and change the history. Any program you run could then do the same.", Control::Switch).not_measured(),
    setting(Area::System, "update-check", "Look for updates", "Asks the download server once a day if there is a new version, and installs nothing by itself. The server sees your IP address but no clips.", Control::Switch).not_measured(),
    setting(Area::System, "elevated-mode", "Paste into administrator windows", "Runs Hoardling as administrator to paste into administrator windows, which trusts your other programs with those rights (Windows only, asked when you start it yourself, never at sign-in). Scheduled backups and editing in another program are then off.", Control::Switch).not_measured(),
    command(Area::System, "status", "Status", "Shows if recording, hotkeys and pasting work, and what to do if one of them does not."),
    command(Area::System, "quit", "Quit", "Closes Hoardling. Nothing is recorded until you start it again."),
    command(Area::CommandLine, "cli-show", "hoardling show", "Opens the window."),
    command(Area::CommandLine, "cli-hide", "hoardling hide", "Closes the window."),
    command(Area::CommandLine, "cli-pause", "hoardling pause", "Stops recording."),
    command(Area::CommandLine, "cli-resume", "hoardling resume", "Starts recording again."),
    command(Area::CommandLine, "cli-list", "hoardling list", "Prints the newest clips, one line each, with their id."),
    command(Area::CommandLine, "cli-print", "hoardling print <id>", "Prints one clip, or sends an image on to a file or another program."),
    command(Area::CommandLine, "cli-search", "hoardling search <words>", "Prints the clips that match, with the same syntax as the search field."),
    command(Area::CommandLine, "cli-copy", "hoardling copy <n>", "Puts the clip at that place in the list on the clipboard."),
    command(Area::CommandLine, "cli-paste", "hoardling paste <n>", "Pastes the clip at that place in the list."),
    command(Area::CommandLine, "cli-add", "hoardling add [text]", "Saves text as a new clip, typed after the command or sent by another program. Other programs can see the words of a command, so send a secret through standard input."),
    command(Area::CommandLine, "cli-export", "hoardling export <file>", "Writes the history, or one clip with --id, to a file. The file is not encrypted."),
    command(Area::CommandLine, "cli-import", "hoardling import <file>", "Adds the clips from a file."),
    command(Area::CommandLine, "cli-backup", "hoardling backup <file>", "Writes a copy of the history, and its .key file beside it if the history is encrypted."),
    command(Area::CommandLine, "cli-compact", "hoardling compact", "Gives the space of deleted clips back to the disk."),
    command(Area::CommandLine, "cli-quit", "hoardling quit", "Closes Hoardling."),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Keymap;
    use crate::lang::Lang;
    use crate::palette::{Applies, Palette};
    use crate::settings::Settings;
    use crate::settings_view::{self, State};
    use crate::{Screen, commands, screens};

    #[test]
    fn nothing_leads_to_what_a_later_version_brings() {
        let mut settings = Settings::default();
        for id in LATER {
            let entry = entry(id).unwrap_or_else(|| panic!("{id} is not described"));
            if entry.control == Control::Switch {
                // Those of each paired computer are not in the settings.
                let _ = settings.set(id, true.into());
            }
        }
        assert!(settings.sync && settings.scripts && settings.encrypted_database);
        let state = State {
            elevated: true,
            lends_rights: true,
            ..State::default()
        };
        for code in ["en", "de"] {
            let lang = Lang::new(code, &[]);
            let sections = settings_view::sections(&settings, state, &lang);
            let palette = Palette::new(&lang, &Keymap::default(), |_| None, |_| Applies::Yes);
            for id in LATER {
                assert!(settings_view::item(&sections, id).is_none(), "{id}");
                let label = lang.label(entry(id).unwrap());
                let hits = palette.list(label, &[id]);
                assert!(hits.iter().all(|hit| hit.row.entry.id != *id), "{id}");
            }
            for section in &sections {
                assert!(section.id != "sync" && !section.groups.is_empty());
                assert!(section.groups.iter().all(|group| !group.items.is_empty()));
            }
        }
        assert!(LATER.iter().all(|id| commands::find(id).is_none()));
        assert!(offered().all(|entry| !LATER.contains(&entry.id)));
        for screen in [Screen::Scripts, Screen::Sync, Screen::Unlock] {
            assert!(screens::is_later(screen), "{screen:?}");
        }
        assert!(is_later("run-script:tidy") && !is_later("pause"));
    }

    #[test]
    fn no_description_names_what_a_later_version_brings() {
        let english = ["sync", "script", "paired", "buffer", "command line", ".key"];
        let german = [
            "synchron",
            "skript",
            "gekoppelt",
            "puffer",
            "befehlszeile",
            ".key",
        ];
        for (code, words) in [("en", english), ("de", german)] {
            let lang = Lang::new(code, &[]);
            for entry in offered() {
                let said = format!("{} {}", lang.label(entry), lang.text(entry)).to_lowercase();
                let named = words.iter().find(|word| said.contains(**word));
                assert_eq!(named, None, "{code} {}", entry.id);
            }
        }
    }
}
