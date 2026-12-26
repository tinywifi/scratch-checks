//! Cuts a tall image into bands a text recogniser accepts, and joins the lines
//! it read in them.

/// A band of rows handed to the engine. It owns the lines whose centre falls
/// in `own_top..own_bottom`; the rest is shared with its neighbours, so a line
/// cut by the edge of one strip is whole in the next.
#[derive(Debug, PartialEq)]
pub struct Strip {
    pub top: u32,
    pub bottom: u32,
    pub own_top: u32,
    pub own_bottom: u32,
}

/// A line of text and its box, in pixels of the whole image.
#[derive(Debug)]
pub struct ReadLine {
    pub text: String,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

pub fn plan(height: u32, limit: u32, overlap: u32) -> Vec<Strip> {
    if height <= limit {
        return vec![Strip {
            top: 0,
            bottom: height,
            own_top: 0,
            own_bottom: height,
        }];
    }
    let overlap = overlap.min(limit / 4);
    let step = limit - 2 * overlap;
    (0..height)
        .step_by(step as usize)
        .map(|own_top| {
            let own_bottom = (own_top + step).min(height);
            Strip {
                top: own_top.saturating_sub(overlap),
                bottom: (own_bottom + overlap).min(height),
                own_top,
                own_bottom,
            }
        })
        .collect()
}

impl Strip {
    fn owns(&self, line: &ReadLine) -> bool {
        let centre = (line.top + line.bottom) / 2.0;
        centre >= self.own_top as f32 && centre < self.own_bottom as f32
    }
}

impl ReadLine {
    fn same_place(&self, other: &ReadLine) -> bool {
        mostly_shared((self.top, self.bottom), (other.top, other.bottom))
            && mostly_shared((self.left, self.right), (other.left, other.right))
    }
}

fn mostly_shared(a: (f32, f32), b: (f32, f32)) -> bool {
    let shared = a.1.min(b.1) - a.0.max(b.0);
    shared * 2.0 > (a.1 - a.0).min(b.1 - b.0)
}

/// The engine may place a line a pixel higher in one strip than in the next,
/// so both strips can own a line on the boundary, or neither. Owned lines go
/// first, then every line no other strip has given for the same place.
pub fn join(strips: &[(Strip, Vec<ReadLine>)]) -> String {
    let lines: Vec<(usize, &ReadLine)> = strips
        .iter()
        .enumerate()
        .flat_map(|(index, (_, lines))| lines.iter().map(move |line| (index, line)))
        .collect();
    let (owned, rest): (Vec<usize>, Vec<usize>) = (0..lines.len()).partition(|&n| {
        let (strip, line) = lines[n];
        strips[strip].0.owns(line)
    });

    let mut kept: Vec<usize> = Vec::new();
    for n in owned.into_iter().chain(rest) {
        let (strip, line) = lines[n];
        let given = kept
            .iter()
            .any(|&k| lines[k].0 != strip && lines[k].1.same_place(line));
        if !given {
            kept.push(n);
        }
    }
    kept.sort_unstable();
    let texts: Vec<&str> = kept.iter().map(|&n| lines[n].1.text.as_str()).collect();
    texts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, top: f32, bottom: f32) -> ReadLine {
        column(text, 40.0, 700.0, top, bottom)
    }

    fn column(text: &str, left: f32, right: f32, top: f32, bottom: f32) -> ReadLine {
        ReadLine {
            text: text.into(),
            left,
            top,
            right,
            bottom,
        }
    }

    // Strips 0..900 and 700..1500 with the boundary at 800.
    fn joined(first: Vec<ReadLine>, second: Vec<ReadLine>) -> String {
        let [upper, lower]: [Strip; 2] = plan(1500, 1000, 100).try_into().expect("two strips");
        assert_eq!((upper.bottom, lower.top, lower.own_top), (900, 700, 800));
        join(&[(upper, first), (lower, second)])
    }

    #[test]
    fn strips_cover_the_image_and_fit_the_limit() {
        assert_eq!(plan(500, 1000, 100).len(), 1);
        let strips = plan(2500, 1000, 100);
        assert_eq!(strips.first().map(|s| s.top), Some(0));
        assert_eq!(strips.last().map(|s| s.bottom), Some(2500));
        for pair in strips.windows(2) {
            assert_eq!(pair[0].own_bottom, pair[1].own_top);
            assert!(pair[1].top < pair[0].bottom, "strips must overlap");
        }
        assert!(strips.iter().all(|s| s.bottom - s.top <= 1000));
    }

    #[test]
    fn a_line_seen_by_both_strips_is_given_once() {
        let found = joined(
            vec![line("above", 720.0, 750.0), line("below", 850.0, 880.0)],
            vec![line("above", 720.0, 750.0), line("below", 850.0, 880.0)],
        );
        assert_eq!(found, "above\nbelow");
    }

    #[test]
    fn a_line_both_strips_disown_is_kept() {
        // Centre 800.5 in the first strip, 799.5 in the second.
        let found = joined(
            vec![line("on the seam", 785.0, 816.0)],
            vec![line("on the seam", 784.0, 815.0)],
        );
        assert_eq!(found, "on the seam");
    }

    #[test]
    fn a_line_both_strips_own_is_given_once() {
        // Centre 799.5 in the first strip, 800.5 in the second.
        let found = joined(
            vec![line("on the seam", 784.0, 815.0)],
            vec![line("on the seam", 785.0, 816.0)],
        );
        assert_eq!(found, "on the seam");
    }

    #[test]
    fn a_line_cut_by_an_edge_comes_from_the_strip_that_has_it_whole() {
        let found = joined(
            vec![
                line("first whole", 685.0, 715.0),
                line("sec0nd", 885.0, 900.0),
            ],
            vec![
                line("f1rst", 700.0, 715.0),
                line("second whole", 885.0, 915.0),
            ],
        );
        assert_eq!(found, "first whole\nsecond whole");
    }

    #[test]
    fn a_line_only_one_strip_could_read_is_kept() {
        let found = joined(vec![line("faint", 850.0, 880.0)], vec![]);
        assert_eq!(found, "faint");
        let found = joined(vec![], vec![line("faint", 720.0, 750.0)]);
        assert_eq!(found, "faint");
    }

    #[test]
    fn columns_split_differently_are_neither_lost_nor_doubled() {
        let whole = || column("left right", 40.0, 700.0, 785.0, 816.0);
        let halves = || {
            vec![
                column("left", 40.0, 300.0, 784.0, 815.0),
                column("right", 400.0, 700.0, 785.0, 816.0),
            ]
        };
        assert_eq!(joined(vec![whole()], halves()), "left\nright");
        assert_eq!(joined(halves(), vec![whole()]), "left\nright");
    }

    #[test]
    fn close_lines_of_one_strip_are_all_kept() {
        let found = joined(
            vec![line("x", 100.0, 130.0), line("2", 95.0, 112.0)],
            vec![],
        );
        assert_eq!(found, "x\n2");
    }
}
