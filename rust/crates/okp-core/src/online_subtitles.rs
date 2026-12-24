/// Inputs that decide whether an online subtitle lookup may leave the machine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OnlineSubtitleSearchContext {
    pub enabled: bool,
    pub provider_configured: bool,
    pub implementation_available: bool,
    pub private_session: bool,
    pub media_available: bool,
}

impl OnlineSubtitleSearchContext {
    /// Current reserved implementation: visible in the UI, explicitly off, and
    /// incapable of authorizing a network request.
    #[must_use]
    pub const fn reserved(private_session: bool, media_available: bool) -> Self {
        Self {
            enabled: false,
            provider_configured: false,
            implementation_available: false,
            private_session,
            media_available,
        }
    }

    #[must_use]
    pub const fn state(self) -> OnlineSubtitleSearchState {
        if !self.enabled {
            OnlineSubtitleSearchState::Disabled
        } else if self.private_session {
            OnlineSubtitleSearchState::PrivateSession
        } else if !self.media_available {
            OnlineSubtitleSearchState::MediaUnavailable
        } else if !self.provider_configured {
            OnlineSubtitleSearchState::ProviderNotConfigured
        } else if !self.implementation_available {
            OnlineSubtitleSearchState::Unavailable
        } else {
            OnlineSubtitleSearchState::Available
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnlineSubtitleSearchState {
    Disabled,
    PrivateSession,
    MediaUnavailable,
    ProviderNotConfigured,
    Unavailable,
    Available,
}

impl OnlineSubtitleSearchState {
    /// The UI badge is deliberately short enough for the compact track popover.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Disabled => "SOON",
            Self::PrivateSession => "PRIVATE",
            Self::MediaUnavailable => "NO MEDIA",
            Self::ProviderNotConfigured => "NO PROVIDER",
            Self::Unavailable => "UNAVAILABLE",
            Self::Available => "READY",
        }
    }

    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Disabled => {
                "Online subtitle search is coming later. No network request will be made."
            }
            Self::PrivateSession => "Online subtitle search is unavailable in a private session.",
            Self::MediaUnavailable => "Open media before searching for subtitles online.",
            Self::ProviderNotConfigured => {
                "No online subtitle provider is configured. No network request will be made."
            }
            Self::Unavailable => {
                "Online subtitle search is currently unavailable. No network request will be made."
            }
            Self::Available => "Search the configured online subtitle provider.",
        }
    }

    /// Future provider code must pass this gate immediately before any lookup.
    #[must_use]
    pub const fn allows_network(self) -> bool {
        matches!(self, Self::Available)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> OnlineSubtitleSearchContext {
        OnlineSubtitleSearchContext {
            enabled: true,
            provider_configured: true,
            implementation_available: true,
            private_session: false,
            media_available: true,
        }
    }

    #[test]
    fn reserved_state_is_disabled_and_never_allows_network() {
        for private_session in [false, true] {
            for media_available in [false, true] {
                let state =
                    OnlineSubtitleSearchContext::reserved(private_session, media_available).state();

                assert_eq!(state, OnlineSubtitleSearchState::Disabled);
                assert_eq!(state.badge(), "SOON");
                assert!(!state.allows_network());
            }
        }
    }

    #[test]
    fn enabled_search_without_a_provider_reports_provider_missing() {
        let state = OnlineSubtitleSearchContext {
            provider_configured: false,
            ..context()
        }
        .state();

        assert_eq!(state, OnlineSubtitleSearchState::ProviderNotConfigured);
        assert_eq!(state.badge(), "NO PROVIDER");
        assert!(!state.allows_network());
    }

    #[test]
    fn unavailable_and_private_states_remain_network_safe() {
        let unavailable = OnlineSubtitleSearchContext {
            implementation_available: false,
            ..context()
        }
        .state();
        let private = OnlineSubtitleSearchContext {
            private_session: true,
            ..context()
        }
        .state();

        assert_eq!(unavailable, OnlineSubtitleSearchState::Unavailable);
        assert_eq!(private, OnlineSubtitleSearchState::PrivateSession);
        assert!(!unavailable.allows_network());
        assert!(!private.allows_network());
        assert!(context().state().allows_network());
    }

    #[test]
    fn enabled_search_without_media_reports_media_unavailable() {
        let state = OnlineSubtitleSearchContext {
            media_available: false,
            ..context()
        }
        .state();

        assert_eq!(state, OnlineSubtitleSearchState::MediaUnavailable);
        assert_eq!(state.badge(), "NO MEDIA");
        assert!(!state.allows_network());
    }
}
