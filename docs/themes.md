# Themes

A theme is a small file of colours that you write yourself. It is TOML, plain
text, and at most 16 KiB large. The setting "Colours from a file" names it; give the
whole path. A file on another computer is not opened.

Hoardling looks at the file while the window is open, so a saved change shows within
a second. The file replaces the colours of the look and the accent colour.

## An example

```toml
version = 1
based-on = "dark"

surface = "#101820"
text = "#eef2f5"
quiet = "#a3b1bd"
line = "#2a3743"
mark = "#51616f"
hover = "#1a2530"
marked = "#24425c"
found = "#24425c"
found-on-marked = "#3a6186"
accent = "#6cb6ff"
on-accent = "#08131d"
```

## What stands in the file

`version` is the version of the theme format. It is 1.

`based-on` is `"light"` or `"dark"`. Every colour that you do not set comes from
that built-in theme, so a file may hold these two lines and one colour.

A colour is written as `"#rrggbb"`. `"#rrggbbaa"` makes it half-transparent,
where `aa` goes from `00`, which does not show, to `ff`, which is solid. The
surface has to be solid.

| Name | Where it shows |
|---|---|
| `surface` | The background of the window. |
| `text` | Clips, the preview, the search text and notices. |
| `quiet` | Ages, hints, and the source and size of a preview. |
| `line` | Lines between the parts of the window. |
| `mark` | The scroll marks and the edge of the window. |
| `hover` | Behind the row under the pointer. |
| `marked` | Behind the other rows of a selection of several clips. |
| `found` | Behind the letters that match the search. |
| `found-on-marked` | The same in a row that is marked. |
| `accent` | Behind the selected row and selected search text. |
| `on-accent` | Text on `accent`. |

## Contrast

Text has to stay readable, so each of these needs a contrast of at least 4.5 to 1:

- `text` on `surface`, `hover`, `marked`, `found` and `found-on-marked`
- `quiet` on `surface` and on `hover`
- `on-accent` on `accent`

The selected row has to stand out, so `accent` on `surface` needs at least 3 to 1.

A half-transparent colour is judged as it looks on what lies under it.

## When a theme is refused

A file with a name that is not listed here, a colour that cannot be read, too
little contrast or a later version is not used at all. Hoardling says what is
wrong and on which line or for which two colours.

While it is refused, the window has the colours of the look.

In a high contrast mode of the system, the theme file is not used.
