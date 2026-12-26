//! What the viewer has chosen last is what opens, however late an earlier answer comes (#1664).
//!
//! A choice gets its number when the viewer makes it. Whatever opens only later, because a server
//! or a disk has to answer first, keeps the number and opens while [`LastChoice::is_last`] says so.
//! What a queue does by itself is no choice.

/// The number of one choice. The default one is from before every choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Choice(u64);

#[derive(Debug, Default)]
pub struct LastChoice {
    /// The last number given.
    given: u64,
    last: Choice,
}

impl LastChoice {
    /// The viewer chooses something now.
    pub fn make(&mut self) -> Choice {
        let choice = self.arrives();
        self.last = choice;
        choice
    }

    /// Something was asked for that may turn out to be no choice, like a link that is refused. It
    /// has its place among the choices, and changes nothing before [`Self::counts`].
    pub fn arrives(&mut self) -> Choice {
        self.given += 1;
        Choice(self.given)
    }

    /// `choice` is one. Returns whether it is the last one: something else may have been chosen
    /// since it arrived.
    pub fn counts(&mut self, choice: Choice) -> bool {
        self.last = self.last.max(choice);
        self.is_last(choice)
    }

    #[must_use]
    pub fn last(&self) -> Choice {
        self.last
    }

    #[must_use]
    pub fn is_last(&self, choice: Choice) -> bool {
        self.last == choice
    }

    /// Whether something was chosen after `choice` arrived.
    #[must_use]
    pub fn has_later_than(&self, choice: Choice) -> bool {
        self.last > choice
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_choice_opens() {
        let mut choices = LastChoice::default();
        let album = choices.make();
        assert!(choices.is_last(album));
        let film = choices.make();
        assert!(!choices.is_last(album) && choices.is_last(film));
    }

    #[test]
    fn a_link_counts_from_when_it_was_followed_and_only_once_it_is_accepted() {
        let mut choices = LastChoice::default();
        let film = choices.make();
        let link = choices.arrives();
        assert!(choices.is_last(film), "the link may be refused");
        assert!(!choices.has_later_than(link));
        assert!(choices.counts(link));
        assert!(!choices.is_last(film));

        let early = choices.arrives();
        let album = choices.make();
        assert!(choices.has_later_than(early));
        assert!(!choices.counts(early), "the album was chosen after it");
        assert!(choices.is_last(album));
    }
}
