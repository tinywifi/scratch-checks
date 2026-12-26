# Scripts

The test `examples_in_the_docs_run` in `scripts.rs` reads this text. Scripts are not part of the
program that people get yet.

A script runs on a clip when it is copied, when it is pasted, or when you ask for it.
It is written in Rhai, a small
embedded language whose syntax resembles Rust and JavaScript. Scripts may
have been copied from the internet, so they only ever see the one clip they are
given. Scripts are off until you turn on "Scripts" in the settings.

## Files

Each script is one file whose name ends in `.rhai`, in the `scripts` folder inside
Hoardling's data folder. Create the folder if it is not there. The file name without
`.rhai` is the name of the script. The first line says when it runs:

| first line       | the script runs            |
|------------------|----------------------------|
| `// use: copy`   | on every copy              |
| `// use: paste`  | on every paste             |
| `// use: demand` | only when you ask for it   |

Scripts for the same use run one after another in the order of their names, ignoring
case. Each one sees what the one before it changed. To set the order, start the names
with numbers, such as `10-links.rhai` and `20-trim.rhai`.

Before each copy or paste, Hoardling looks at the names, sizes and times of the files
and reads them again if anything differs. So a new or edited script counts at once. A
change of permissions alone is seen when you open the list of scripts, or after two
minutes without a copy or paste.

A file may be at most 64 KiB, and only the first 32 files that are switched on run. Files whose name starts
with a dot are ignored. A name that ends in `.rhai.txt`, which some editors make, does not
run; rename the file. One copy or paste can take about 15 seconds at worst, and
longer with many slow scripts: after 10 seconds no script may start a program, and a
script that has started is stopped only by its own limits. If a script is still waiting
to run after 10 seconds, none of the changes of any script are kept, even if no script
failed.

**A clip is kept when the script that would have dropped it fails.** If a script for
that use fails or cannot run, none of the changes are kept and the message names the
script and the line. The scripts after it still run, so that one of them can still drop
the clip.

A file that does not say its use, because of a typo in the first line or because it
cannot be read as text, never runs. It is named in a message at a copy or paste, once
until the files are read again. The other scripts run and their changes are kept.

## The clip

The script has one variable, `clip`:

| field         | type            | writable |
|---------------|-----------------|----------|
| `clip.text`   | string or `()`  | yes      |
| `clip.title`  | string or `()`  | yes      |
| `clip.group`  | string or `()`  | yes      |
| `clip.app`    | string or `()`  | no       |

`clip.app` is the program the clip was copied from: its file name on Windows, such as
`notepad.exe`, and its bundle identifier on macOS, such as `com.apple.TextEdit`. To find the identifier of an app on a Mac, run
`osascript -e 'id of app "1Password"'` in Terminal with the name of the app.

`()` means the value is absent, for example `clip.text` on an image. Assigning `()`
clears a field. Assigning any other type (a number, say) is an error that names the
line.

A script sees only the plain text. When it changes the text, the other formats of the clip,
such as HTML and RTF, no longer fit and are removed.

## Functions

- `skip()` drops the clip and stops the script. On copy the clip is not saved, on paste nothing
  is pasted and the clip stays, on demand Hoardling asks and then deletes it.
- `matches(text, pattern)` is true when the regular expression matches anywhere in text.
- `replace(text, pattern, with)` replaces every match; `$1` style references work in `with`.
- `run(name, text)` gives text to a program from your list and returns what the program wrote.
  See [Programs](#programs).

Patterns use the Rust `regex` syntax, which never backtracks. A pattern may be at most
1,000 bytes and must compile to a program of at most 64 KiB. The text searched may be at
most 64 KiB; longer text is an error, not a partial match. A `replace` text may be at most
1 KiB, and the result at most 4 MiB. Worst pattern found within these caps, on 64 KiB of
`a`, release build: 3.3 ms for `matches` (`(a|aa|aaa|aaaa){1,100}b`). `replace` is slower because it
needs capture groups, so a pattern may have at most 16 groups and the run is checked against
the 250 ms limit between matches. Some patterns make `replace` search the rest of the text
again after every match, for example `a*b|a` on a long run of `a`. On text near the size
limit those end with the time limit error.

The usual Rhai string, array, map and math functions are available. Not available:
`eval`, modules and `import`, files, network, timers, and any program that is not on the list. `print` and `debug` do nothing.

## Programs

A script can start a program only when "Let scripts start programs" is on, and only one from the
list in the settings. The script says the name of an entry. The path and the arguments come from
the settings, so a script cannot change them. Without the switch, `run` is an error.

A listed program can do anything you can, including reading files and using the network, so list
only what you trust.

A script that you run on demand starts its programs at once. Hoardling asks only before it changes
or drops the clip.

- There is no shell. Each argument reaches the program as it is written, so `*`, `$HOME`, `%PATH%`,
  `|` and `>` have no special meaning. A Windows batch file is the exception, since Windows runs it
  with `cmd.exe`: its arguments are escaped, and one that cannot be is an error.
- Give the full path. A name alone is looked up in `PATH`, which is often shorter for an app than
  in a terminal, above all on macOS. Windows looks in Hoardling's own folder and its system folders
  first, so another program of the same name may run.
- The text goes to standard input as UTF-8. Standard output has to be UTF-8 too; anything else is an
  error. It is returned as it is, with the line end that most programs add. `trim()` removes it.
- What the program writes to standard error is thrown away, because it may contain the clip.
- A program has 5 seconds and may write 4 MiB. Past either limit it is ended, and `run` is an
  error; a cut-off output is never returned.
- An exit code other than 0 is an error that shows the code.
- `run` waits until the program and everything it started have closed the output. On Windows a
  process that was started in the background usually keeps the output open until it ends, even if
  its own output goes elsewhere, so there `run` waits for it too. When `run` returns, whatever is
  still running of them is ended. A process on macOS that moves to another process group or session
  gets away from this.

Time spent waiting for programs does not count against the 250 ms below. It has a limit of its own:
once a script has waited 5 seconds in total, the next `run` is an error. The script and its programs
together therefore take up to about 10 seconds at worst.

An error from `run` stops the script and leaves the clip as it was, unless the script catches it
with `try { ... } catch { ... }`.

## Limits

A run stops with an error, and the clip stays unchanged, when it exceeds any of:

- 1,000,000 operations
- 250 ms of wall time, without the time spent waiting for programs
- strings of 4 MiB, arrays of 10,000 items
- function call depth of 32

A clip with any field over 4 MiB is not given to scripts: the run fails with an error and
the clip is kept as it was.

Maps have no item cap when filled with `m[key] = value`, because Rhai cannot enforce one on
that path. Their growth is bounded only by the operation and time limits: with distinct values of almost 4 MiB each the peak was about 30 MB.

Errors carry the line number of the failing statement.

## Examples

On copy, drop clips from a password manager (on a Mac, check the two identifiers with
`osascript -e 'id of app "1Password"'` and `osascript -e 'id of app "KeePassXC"'`):

```rust
// use: copy
if clip.app == "KeePassXC.exe" || clip.app == "1Password.exe"
    || clip.app == "org.keepassxc.keepassxc" || clip.app == "com.1password.1password" {
    skip();
}
```

On copy, strip tracking parameters from links and file them in a group. It also removes a
`?` or `&` at the end of a link that had no such parameter:

```rust
// use: copy
if clip.text != () && clip.text.bytes <= 65536 && matches(clip.text, "^https?://\\S+$") {
    let link = replace(clip.text, "([?&])(utm_[a-z_]+=[^&#]*&?)+", "$1");
    clip.text = replace(link, "[?&]($|#)", "$1");
    clip.group = "links";
}
```

On paste, leave out the spaces and empty lines at the end:

```rust
// use: paste
// Patterns search at most 64 KiB, so a longer text is left as it is.
if clip.text != () && clip.text.bytes <= 65536 {
    clip.text = replace(clip.text, "\\s+$", "");
}
```

On demand, sort the lines with a program listed as `sort`:

```rust
// use: demand
if clip.text != () {
    clip.text = run("sort", clip.text);
}
```
