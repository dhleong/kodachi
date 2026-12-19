use bytes::{BufMut, Bytes, BytesMut};

use crate::app::processing::ansi::Ansi;

pub struct ProcessAnsiResult {
    pub maybe_incomplete: bool,
}

pub fn process_ansi_byte_ranges(
    bytes: &Bytes,
    mut f: impl FnMut(usize, usize),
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
            // ESC (resets the state always)
            (true, 0x1b, _, _) => {
                maybe_csi = true;
                in_csi = false;
                ansi_start = index;
            }

            (true, b'[', true, false) => {
                maybe_csi = false;
                in_csi = true;
            }

            // Non-CSI escape (eg ESC 7, ESC ( B): skip intermediates, then end
            (true, 0x20..=0x2f, true, false) => {}
            (true, 0x30..=0x7e, true, false) => {
                maybe_csi = false;
                f(ansi_start, index);
            }

            // CSI parameter/intermediate bytes
            (true, 0x20..=0x3f, false, true) => {}

            // Detect ending
            (true, as_byte, false, true) if (0x40..=0x7e).contains(&as_byte) => {
                in_csi = false;

                f(ansi_start, index);
            }

            // Malformed: let the handler consume whatever it is  and reset state
            (_, _, true, _) | (_, _, _, true) => {
                maybe_csi = false;
                in_csi = false;
                // NOTE: We don't give it the current character in the ansi
                // range since it's *probably* unrelated to this malformed
                // escape sequence. The -1 is definitely safe since we must
                // have consumed at least one index to get into this state!
                f(ansi_start, index - 1);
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
    process_ansi_byte_ranges(bytes, |ansi_start, ansi_end| {
        let was_color = bytes[ansi_end] == b'm' && bytes[ansi_start + 1] == b'[';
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
        fn tilde_terminated_csi() {
            assert_eq!(
                filter_non_color_ansi(Ansi::from("a\x1b[3~b\x1b[2Jc\x1b[0md")),
                Ansi::from("abc\x1b[0md")
            )
        }

        #[test]
        fn non_csi_escapes() {
            assert_eq!(
                filter_non_color_ansi(Ansi::from("a\x1b7b\x1b(Bc\x1b[2Jd\x1b8")),
                Ansi::from("abcd")
            )
        }

        #[test]
        fn malformed_sequence_dropped() {
            assert_eq!(
                filter_non_color_ansi(Ansi::from("a\x1b\nb\x1b[2Jc")),
                Ansi::from("a\nbc")
            );
            assert_eq!(
                filter_non_color_ansi(Ansi::from("a\x1b[3◈b")),
                Ansi::from("a◈b")
            );
        }

        #[test]
        fn non_ascii_preserved() {
            assert_eq!(
                filter_non_color_ansi(Ansi::from("\x1b[2J◈ hi\x1b[1;36m▓")),
                Ansi::from("◈ hi\x1b[1;36m▓")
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
