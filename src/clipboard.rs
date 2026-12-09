use crate::protocol::{CLIP_LIMIT, Revision};

pub struct ClipboardTracker {
    device: [u8; 32],
    latest: Revision,
}

impl ClipboardTracker {
    pub fn new(device: [u8; 32]) -> Self {
        Self {
            device,
            latest: Revision::default(),
        }
    }

    pub fn local(&mut self) -> Revision {
        self.latest = Revision(self.latest.0.saturating_add(1), self.device);
        self.latest
    }

    /// An accepted revision can carry no text when the source clipboard must be ignored.
    pub fn remote(
        &mut self,
        peer: [u8; 32],
        revision: Revision,
        text: Option<String>,
    ) -> Option<Option<String>> {
        if revision.1 != peer
            || revision.0 >= u64::MAX - 1
            || revision <= self.latest
            || text.as_ref().is_some_and(|value| value.len() > CLIP_LIMIT)
        {
            return None;
        }
        self.latest = revision;
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CLIP_LIMIT, Revision};

    #[test]
    fn simultaneous_text_converges_by_device_and_repeated_copy_advances() {
        let mut first = ClipboardTracker::new([1; 32]);
        let mut second = ClipboardTracker::new([2; 32]);
        let one = first.local();
        let two = second.local();
        assert_eq!(
            first.remote([2; 32], two, Some("日本語\n🍄".into())),
            Some(Some("日本語\n🍄".into()))
        );
        assert_eq!(second.remote([1; 32], one, Some("older".into())), None);
        assert_eq!(first.local(), Revision(2, [1; 32]));
    }

    #[test]
    fn invalid_size_and_untrusted_origin_cannot_replace_clipboard() {
        let mut tracker = ClipboardTracker::new([1; 32]);
        assert_eq!(
            tracker.remote([2; 32], Revision(7, [3; 32]), Some("unexpected".into())),
            None
        );
        assert_eq!(
            tracker.remote(
                [2; 32],
                Revision(2, [2; 32]),
                Some("x".repeat(CLIP_LIMIT + 1))
            ),
            None
        );
        assert_eq!(
            tracker.remote([2; 32], Revision(1, [2; 32]), Some("accepted".into())),
            Some(Some("accepted".into()))
        );
    }
}
