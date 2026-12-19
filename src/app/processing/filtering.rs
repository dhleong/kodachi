use bytes::{BufMut, Bytes, BytesMut};

use crate::app::processing::ansi::Ansi;

pub struct ProcessAnsiResult {
    pub maybe_incomplete: bool,
}

pub fn process_ansi_byte_ranges(
    bytes: &Bytes,
    mut f: impl FnMut(char, usize, usize),
) -> ProcessAnsiResult {
    // NOTE: This is kinda quick and dirty. There are surely other
    // sequences that it would be nice of us to filter out, but
    // this is pretty cheap in the common case where nothing needs doing.
    let mut maybe_csi = false;
    let mut in_csi = false;
    let mut ansi_start = 0usize;

    let raw = std::str::from_utf8(bytes).unwrap();
    for (index, ch) in raw.char_indices() {
        match (ch.is_ascii(), ch as u8, maybe_csi, in_csi) {
            // ESC
            (true, 0x1b, false, false) => {
                maybe_csi = true;
                in_csi = false;
                ansi_start = index;
            }

            (true, b'[', true, false) => {
                maybe_csi = false;
                in_csi = true;
            }

            // Detect ending
            (true, as_byte, false, true) if (0x40..0x7E).contains(&as_byte) => {
                in_csi = false;

                f(ch, ansi_start, index);
            }

            _ => {}
        };
    }

    ProcessAnsiResult {
        maybe_incomplete: maybe_csi || in_csi,
    }
}

pub fn filter_non_color_ansi(ansi: Ansi) -> Ansi {
    // NOTE: This is kinda quick and dirty. There are surely other
    // sequences that it would be nice of us to filter out, but
    // this is pretty cheap in the common case where nothing needs doing.

    let mut range_start = 0usize;

    let mut filtered = BytesMut::new();
    let mut mutated = false;

    let bytes = ansi.as_bytes_ref();
    process_ansi_byte_ranges(bytes, |ch, ansi_start, ansi_end| {
        let was_color = ch == 'm';
        if !was_color {
            mutated = true;
            filtered.put_slice(&bytes[range_start..ansi_start]);
            range_start = ansi_end + 1;
        }
    });

    if mutated {
        filtered.put_slice(&bytes[range_start..bytes.len()]);
        Ansi::from(filtered.freeze())
    } else {
        ansi
    }
}

#[cfg(test)]
mod test {
    #[cfg(test)]
    mod test_filter_non_color_ansi {
        use crate::app::processing::{ansi::Ansi, filtering::filter_non_color_ansi};
        #[test]
        fn ansi_alone() {
            assert_eq!(filter_non_color_ansi(Ansi::from("\x1b[2J")), Ansi::from(""))
        }

        #[test]
        fn color_preserved() {
            assert_eq!(
                filter_non_color_ansi(Ansi::from("\x1b[32m")),
                Ansi::from("\x1b[32m")
            )
        }

        #[test]
        fn ansi_in_middle() {
            assert_eq!(
                filter_non_color_ansi(Ansi::from("amity\x1b[2Jblight")),
                Ansi::from("amityblight")
            )
        }

        #[test]
        fn color_in_middle() {
            assert_eq!(
                filter_non_color_ansi(Ansi::from("amity\x1b[32mblight")),
                Ansi::from("amity\x1b[32mblight")
            )
        }
    }
}
