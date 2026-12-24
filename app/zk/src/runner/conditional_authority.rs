//! Shared ordered basis-authority state machine for conditional Umbriel Longcat.
//!
//! Both `--backend umbriel --umbriel-control conditional`
//! (`winstate_conditional.rs`, direct Winstate M3) and the legacy capture-based
//! `control.rs` + `mod.rs` path (retained for unit tests) fold every ordered
//! native update through [`NativeAuthority`] while coalescing `Episode::decide`
//! to the caught-up cut.
//! This ensures queued external edits (including same-pixel `A -> B -> A`
//! excursions across drain boundaries), column/member disappearances, and
//! in-flight receipt/observation reorderings are handled identically.

#[derive(Clone, Debug, PartialEq, Eq)]
enum AuthorityState<B> {
    /// No command in flight; `accepted` is the only valid observed basis.
    Idle { accepted: B },
    /// A whole-column `layout-allocate` command is awaiting its native receipt.
    InFlight {
        prior: B,
        proposed: Option<B>,
        first_non_prior: Option<B>,
    },
    /// Native receipt `Handled(accepted)` arrived before the ordered event
    /// stream delivered `accepted`. Pre-commit `prior` frames remain valid
    /// until deadline; any third-party basis revokes authority immediately.
    AwaitingBasis { prior: B, accepted: B },
    /// Authority has been revoked and cannot be revived by a subsequent return
    /// to an earlier basis or by a late `Handled` receipt.
    Revoked { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeAuthority<B> {
    state: AuthorityState<B>,
}

impl<B: PartialEq + Clone> NativeAuthority<B> {
    pub fn new(initial: B) -> Self {
        Self {
            state: AuthorityState::Idle { accepted: initial },
        }
    }

    pub fn is_revoked(&self) -> bool {
        matches!(self.state, AuthorityState::Revoked { .. })
    }

    pub fn is_awaiting_basis(&self) -> bool {
        matches!(self.state, AuthorityState::AwaitingBasis { .. })
    }

    pub fn can_submit(&self, observed: &B) -> bool {
        matches!(&self.state, AuthorityState::Idle { accepted } if accepted == observed)
    }

    pub fn accepted_basis(&self) -> Option<&B> {
        match &self.state {
            AuthorityState::Idle { accepted } | AuthorityState::AwaitingBasis { accepted, .. } => {
                Some(accepted)
            }
            AuthorityState::InFlight { prior, .. } => Some(prior),
            AuthorityState::Revoked { .. } => None,
        }
    }

    /// Latches revocation if not already revoked, returning `Some(reason)` only
    /// on the transition into `Revoked`.
    pub fn revoke(&mut self, reason: impl Into<String>) -> Option<String> {
        if self.is_revoked() {
            return None;
        }
        let reason = reason.into();
        self.state = AuthorityState::Revoked {
            reason: reason.clone(),
        };
        Some(reason)
    }

    /// Records that a whole-column command has been dispatched against the
    /// current accepted basis, optionally supplying the exact proposed basis.
    pub fn begin_in_flight(&mut self, proposed: Option<B>) -> Result<(), String> {
        match &self.state {
            AuthorityState::Idle { accepted } => {
                self.state = AuthorityState::InFlight {
                    prior: accepted.clone(),
                    proposed,
                    first_non_prior: None,
                };
                Ok(())
            }
            AuthorityState::Revoked { reason } => Err(reason.clone()),
            AuthorityState::InFlight { .. } => Err("native command already in flight".into()),
            AuthorityState::AwaitingBasis { .. } => {
                Err("still awaiting previously accepted native basis".into())
            }
        }
    }

    /// Folds one ordered basis observation.
    ///
    /// Idempotent when called repeatedly with the same observation; returns
    /// `Some(reason)` if and only if this observation newly revokes authority.
    pub fn observe_basis(&mut self, observed: &B) -> Option<String> {
        match &mut self.state {
            AuthorityState::Revoked { .. } => None,
            AuthorityState::Idle { accepted } => {
                if observed == accepted {
                    None
                } else {
                    self.revoke(
                        "native basis changed independently; no automatic rebasing or restoration",
                    )
                }
            }
            AuthorityState::AwaitingBasis { prior, accepted } => {
                if observed == accepted {
                    let accepted = accepted.clone();
                    self.state = AuthorityState::Idle { accepted };
                    None
                } else if observed == prior {
                    None
                } else {
                    self.revoke(
                        "native basis changed independently while awaiting accepted basis; no automatic rebasing or restoration",
                    )
                }
            }
            AuthorityState::InFlight {
                prior,
                proposed,
                first_non_prior,
            } => {
                if let Some(expected_proposed) = proposed
                    && observed != prior
                    && observed != expected_proposed
                {
                    return self.revoke(
                        "native basis changed independently while command was in flight; no automatic rebasing or restoration",
                    );
                }
                match first_non_prior {
                    None => {
                        if observed == prior {
                            None
                        } else {
                            *first_non_prior = Some(observed.clone());
                            None
                        }
                    }
                    Some(first) => {
                        if observed == first {
                            None
                        } else {
                            self.revoke(
                                "native basis diverged while command was in flight; no automatic rebasing or restoration",
                            )
                        }
                    }
                }
            }
        }
    }

    /// Folds an ordered observation where the tracked column, workspace,
    /// allocation, or compatible layout context is absent.
    pub fn observe_absent(&mut self, reason: impl Into<String>) -> Option<String> {
        self.revoke(reason)
    }

    /// Incorporates a validated `Handled(accepted)` native receipt.
    ///
    /// If authority was already revoked by an intervening observation, remains
    /// `Revoked` so the caller can record transmission evidence without
    /// reviving authority. Returns `Some(reason)` if the receipt itself exposes
    /// a prior in-flight excursion.
    pub fn accept_receipt(&mut self, accepted: B) -> Option<String> {
        let current = std::mem::replace(
            &mut self.state,
            AuthorityState::Revoked {
                reason: String::new(),
            },
        );
        match current {
            AuthorityState::Revoked { reason } => {
                self.state = AuthorityState::Revoked { reason };
                None
            }
            AuthorityState::InFlight {
                prior,
                proposed,
                first_non_prior,
            } => {
                if proposed.as_ref().is_some_and(|p| p != &accepted) {
                    let reason =
                        "accepted native receipt basis did not match submitted request".to_owned();
                    self.state = AuthorityState::Revoked {
                        reason: reason.clone(),
                    };
                    return Some(reason);
                }
                match first_non_prior {
                    None => {
                        self.state = AuthorityState::AwaitingBasis { prior, accepted };
                        None
                    }
                    Some(first) if first == accepted => {
                        self.state = AuthorityState::Idle { accepted };
                        None
                    }
                    Some(_) => {
                        let reason = "observed native basis during in-flight command did not match accepted receipt".to_owned();
                        self.state = AuthorityState::Revoked {
                            reason: reason.clone(),
                        };
                        Some(reason)
                    }
                }
            }
            AuthorityState::Idle { accepted: prior } => {
                self.state = AuthorityState::AwaitingBasis { prior, accepted };
                None
            }
            AuthorityState::AwaitingBasis { accepted: prior, .. } => {
                self.state = AuthorityState::AwaitingBasis { prior, accepted };
                None
            }
        }
    }

    /// Incorporates a non-`Handled` receipt (`Unsent`, `Rejected`, or
    /// `PossiblySent`).
    pub fn finish_without_commit(&mut self, uncertain: bool) -> Option<String> {
        if self.is_revoked() {
            return None;
        }
        if uncertain {
            return self.revoke(
                "uncertain native group transmission; authority revoked without replay",
            );
        }
        let current = std::mem::replace(
            &mut self.state,
            AuthorityState::Revoked {
                reason: String::new(),
            },
        );
        match current {
            AuthorityState::InFlight {
                prior,
                first_non_prior,
                ..
            } => {
                if first_non_prior.is_some() {
                    let reason =
                        "native basis changed independently while unapplied command was in flight"
                            .to_owned();
                    self.state = AuthorityState::Revoked {
                        reason: reason.clone(),
                    };
                    Some(reason)
                } else {
                    self.state = AuthorityState::Idle { accepted: prior };
                    None
                }
            }
            other => {
                self.state = other;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_basis_never_revokes_but_aba_excursion_latches_revoked() {
        let mut auth = NativeAuthority::new("A");
        assert!(auth.observe_basis(&"A").is_none());
        assert!(auth.observe_basis(&"A").is_none());
        assert!(auth.can_submit(&"A"));

        assert!(auth.observe_basis(&"B").is_some());
        assert!(auth.is_revoked());
        // Returning to A must NOT revive authority.
        assert!(auth.observe_basis(&"A").is_none());
        assert!(auth.is_revoked());
        assert!(!auth.can_submit(&"A"));
    }

    #[test]
    fn in_flight_observation_before_receipt_settles_without_waiting() {
        let mut auth = NativeAuthority::new("A");
        auth.begin_in_flight(Some("P")).unwrap();
        assert!(auth.observe_basis(&"A").is_none());
        assert!(auth.observe_basis(&"P").is_none());
        assert!(auth.observe_basis(&"P").is_none());
        assert!(auth.accept_receipt("P").is_none());
        assert!(!auth.is_revoked());
        assert!(!auth.is_awaiting_basis());
        assert!(auth.can_submit(&"P"));
    }

    #[test]
    fn in_flight_third_party_excursion_stays_revoked_after_late_handled_receipt() {
        // With known proposed basis: X revokes immediately, return to P + late Handled(P) stays revoked.
        let mut auth = NativeAuthority::new("A");
        auth.begin_in_flight(Some("P")).unwrap();
        assert!(auth.observe_basis(&"X").is_some());
        assert!(auth.is_revoked());
        assert!(auth.observe_basis(&"P").is_none());
        assert!(auth.accept_receipt("P").is_none());
        assert!(auth.is_revoked());
        assert!(!auth.can_submit(&"P"));

        // Reversion P -> A -> P while in flight also revokes and stays revoked after late Handled(P).
        let mut auth2 = NativeAuthority::new("A");
        auth2.begin_in_flight(Some("P")).unwrap();
        assert!(auth2.observe_basis(&"P").is_none());
        assert!(auth2.observe_basis(&"A").is_some());
        assert!(auth2.observe_basis(&"P").is_none());
        assert!(auth2.accept_receipt("P").is_none());
        assert!(auth2.is_revoked());

        // With unknown proposed basis (None): X -> P revokes on second transition; X alone revokes on Handled(P).
        let mut auth3 = NativeAuthority::new("A");
        auth3.begin_in_flight(None).unwrap();
        assert!(auth3.observe_basis(&"X").is_none());
        assert!(auth3.accept_receipt("P").is_some());
        assert!(auth3.is_revoked());
    }

    #[test]
    fn receipt_before_observation_tolerates_prior_then_catches_post_settle_aba() {
        let mut auth = NativeAuthority::new("A");
        auth.begin_in_flight(Some("P")).unwrap();
        assert!(auth.accept_receipt("P").is_none());
        assert!(auth.is_awaiting_basis());
        // Pre-commit A snapshot is still tolerated.
        assert!(auth.observe_basis(&"A").is_none());
        assert!(auth.is_awaiting_basis());
        // Observed P clears awaiting_basis -> Idle(P).
        assert!(auth.observe_basis(&"P").is_none());
        assert!(!auth.is_awaiting_basis());
        assert!(auth.can_submit(&"P"));
        // Queued B then P immediately revokes on B and stays revoked on P!
        assert!(auth.observe_basis(&"B").is_some());
        assert!(auth.observe_basis(&"P").is_none());
        assert!(auth.is_revoked());
    }

    #[test]
    fn column_disappearance_and_reappearance_latches_revoked() {
        let mut auth = NativeAuthority::new("A");
        assert!(auth.observe_absent("column disappeared").is_some());
        assert!(auth.observe_basis(&"A").is_none());
        assert!(auth.is_revoked());
    }
}
