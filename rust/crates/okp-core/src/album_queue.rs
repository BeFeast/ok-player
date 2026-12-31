//! Album streams are single-use grants. The public queue identifies songs
//! by their original album slot, while the decoder sees only the current
//! recording and at most one successor. Queue edits never modify the album.
pub mod handoff;

#[derive(Debug, Clone, Copy)]
pub enum AlbumEdit {
    PlayNext,
    MoveToEnd,
    Remove,
}

#[derive(Debug, Clone)]
pub struct AlbumQueue {
    order: Vec<usize>,
    cursor: usize,
    decoder_position: usize,
    prepared: Option<usize>,
}

impl AlbumQueue {
    pub fn new(start: usize, count: usize) -> Option<Self> {
        // The count crosses the C ABI. Bound the working copy even if the
        // caller didn't get it from a validated catalogue page.
        (start < count && count <= 1_000_000).then(|| Self {
            order: (0..count).collect(),
            cursor: start,
            decoder_position: 0,
            prepared: None,
        })
    }

    pub fn current(&self) -> usize {
        self.order[self.cursor]
    }

    pub fn order(&self) -> &[usize] {
        &self.order
    }

    pub fn prepared(&self) -> Option<usize> {
        self.prepared
    }

    pub fn next_request(&self) -> Option<usize> {
        if self.prepared.is_some() {
            return None;
        }
        self.order.get(self.cursor + 1).copied()
    }

    pub fn submitted(&mut self, index: usize) -> bool {
        if self.next_request() != Some(index) {
            return false;
        }
        self.prepared = Some(index);
        true
    }

    /// Build a proposal so the decoder can release a displaced grant first.
    /// An open menu must not retarget the new song after an auto-advance.
    pub fn edited(&self, current: usize, target: usize, edit: AlbumEdit) -> Option<Self> {
        if current != self.current() || target == current {
            return None;
        }
        let offset = self.order.iter().position(|&song| song == target)?;
        let mut result = self.clone();
        result.order.remove(offset);
        if offset < result.cursor {
            result.cursor -= 1;
        }
        match edit {
            AlbumEdit::PlayNext => result.order.insert(result.cursor + 1, target),
            AlbumEdit::MoveToEnd => result.order.push(target),
            AlbumEdit::Remove => {}
        }
        if result.prepared.is_some()
            && result.prepared != result.order.get(result.cursor + 1).copied()
        {
            // playlist-clear leaves the playing entry at mpv position zero.
            result.decoder_position = 0;
            result.prepared = None;
        }
        Some(result)
    }

    /// The decoder's playlist starts at zero, including for an album opened
    /// midway through a disc. Ignore late and unsubmitted positions.
    pub fn observe(&mut self, position: usize) {
        if position == self.decoder_position + 1 && self.prepared.is_some() {
            self.drained();
        }
    }

    /// At EOF with an idle decoder playlist-pos is no longer available.
    pub fn drained(&mut self) {
        if self.prepared.take().is_some() {
            self.cursor += 1;
            self.decoder_position += 1;
        }
    }

    /// The decoder advanced in the interval between observing the old
    /// position and clearing its look-ahead. The new song is now slot zero.
    pub fn advanced_during_clear(&mut self) {
        self.drained();
        self.decoder_position = 0;
    }

    /// The decoder has the current song and nothing else, at slot zero.
    pub fn reloaded(&mut self) {
        self.decoder_position = 0;
        self.prepared = None;
    }

    pub fn finished(&self) -> bool {
        self.cursor + 1 == self.order.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drained_playlist_accounts_for_a_track_shorter_than_one_poll() {
        let mut queue = AlbumQueue::new(2, 4).unwrap();
        assert!(queue.submitted(3));
        queue.drained();
        assert_eq!(queue.current(), 3);
        assert!(queue.finished());
    }

    #[test]
    fn album_from_second_song_prefetches_once_and_advances_on_decoder_transition() {
        assert!(AlbumQueue::new(0, 0).is_none());
        assert!(AlbumQueue::new(2, 2).is_none());
        let mut queue = AlbumQueue::new(1, 4).unwrap();
        assert_eq!(queue.next_request(), Some(2));
        assert!(!queue.submitted(3));
        queue.observe(1);
        assert_eq!(queue.current(), 1);
        assert!(queue.submitted(2));
        assert_eq!(queue.current(), 1);
        assert!(!queue.submitted(2));
        assert_eq!(queue.next_request(), None);
        queue.observe(1);
        queue.observe(0);
        assert_eq!(queue.current(), 2);
        assert!(!queue.finished());
        assert!(queue.submitted(3));
        queue.observe(2);
        assert!(queue.finished());
        assert_eq!(queue.next_request(), None);
    }

    #[test]
    fn moving_an_earlier_song_changes_the_next_grant_without_restarting_the_current_song() {
        let mut queue = AlbumQueue::new(1, 5).unwrap();
        assert!(queue.submitted(2));
        queue.observe(1);
        assert!(queue.submitted(3));
        let mut edited = queue.edited(2, 0, AlbumEdit::PlayNext).unwrap();
        assert_eq!(queue.order(), &[0, 1, 2, 3, 4]);
        assert_eq!(edited.order(), &[1, 2, 0, 3, 4]);
        assert_eq!(edited.current(), 2);
        assert_eq!(edited.prepared(), None);
        assert!(!edited.submitted(3));
        assert!(edited.submitted(0));
        edited.observe(0);
        assert_eq!(edited.current(), 2);
        edited.observe(1);
        assert_eq!(edited.current(), 0);
        assert_eq!(edited.next_request(), Some(3));
    }

    #[test]
    fn automatic_transition_during_an_edit_rebases_the_decoder() {
        let mut queue = AlbumQueue::new(1, 4).unwrap();
        assert!(queue.submitted(2));
        queue.advanced_during_clear();
        assert_eq!(queue.current(), 2);
        assert!(queue.submitted(3));
        queue.observe(1);
        assert_eq!(queue.current(), 3);
        assert!(queue.finished());
    }

    #[test]
    fn a_song_that_loads_again_is_the_only_one_of_the_decoder() {
        let mut queue = AlbumQueue::new(0, 3).unwrap();
        assert!(queue.submitted(1));
        queue.observe(1);
        assert!(queue.submitted(2));
        queue.reloaded();
        assert_eq!((queue.current(), queue.prepared()), (1, None));
        assert!(queue.submitted(2));
        queue.observe(0);
        assert_eq!(queue.current(), 1);
        queue.observe(1);
        assert_eq!(queue.current(), 2);
    }

    #[test]
    fn edits_retain_valid_lookahead_and_do_not_retarget_stale_actions() {
        let mut queue = AlbumQueue::new(1, 5).unwrap();
        assert!(queue.submitted(2));
        let queue = queue.edited(1, 3, AlbumEdit::MoveToEnd).unwrap();
        assert_eq!(queue.order(), &[0, 1, 2, 4, 3]);
        assert_eq!(queue.prepared(), Some(2));
        let mut queue = queue.edited(1, 0, AlbumEdit::Remove).unwrap();
        assert_eq!(queue.prepared(), Some(2));
        assert_eq!(queue.current(), 1);
        queue.observe(1);
        assert_eq!(queue.current(), 2);
        assert!(queue.edited(1, 4, AlbumEdit::Remove).is_none());
        assert!(queue.edited(2, 0, AlbumEdit::PlayNext).is_none());
        assert!(queue.edited(2, 2, AlbumEdit::MoveToEnd).is_none());
        let mut queue = queue.edited(2, 4, AlbumEdit::Remove).unwrap();
        assert!(queue.submitted(3));
        let queue = queue.edited(2, 3, AlbumEdit::Remove).unwrap();
        assert!(queue.finished());
        assert_eq!(queue.next_request(), None);
        assert_eq!(queue.order(), &[1, 2]);
        assert!(AlbumQueue::new(0, usize::MAX).is_none());
    }
}
