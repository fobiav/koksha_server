//! Access policy: every "may this user do this" check.
//!
//! Handlers do not check rights themselves: they call a function from here and get `Ok(())` or an
//! [`ApiError`] with the code `forbidden`/`not_found`. This keeps the rules (registration,
//! contacts, blocks, roles) in one place, the same for clients and federation.

use koksha_proto::contacts::InviteRight;
use koksha_proto::discovery::{Offers, RegistrationMode};
use koksha_proto::room::{Membership, Role, RoomKind, RoomMember};
use koksha_proto::{ApiError, ErrorCode};
use subtle::ConstantTimeEq;

use crate::config::Config;
use crate::storage::{Storage, StorageError};

/// A refusal of the policy or an error of reading data needed for the decision.
#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("{}", .0.message)]
    Denied(ApiError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl From<ApiError> for PolicyError {
    fn from(e: ApiError) -> Self {
        Self::Denied(e)
    }
}

fn forbidden(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Forbidden, message)
}

fn hidden_room() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "no such room")
}

/// Actions in a room that need rights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomAction {
    /// Read the state and history, mark as read.
    View,
    /// Send events.
    Send,
    /// Delete someone else's event.
    RedactOthers,
    /// Pin or unpin a message.
    Pin,
    /// Add a member.
    Invite,
    /// Remove a member.
    Kick,
    /// Name and avatar.
    Edit,
    /// Create a channel in a space.
    CreateChannel,
    /// Assign a role.
    SetRole,
    /// Leave.
    Leave,
    /// Call (join a call, decline it).
    Call,
    /// Mute another participant of a call.
    Mute,
    /// Delete the room completely.
    Delete,
}

/// A party of a conversation: the address and, if on this server, the `user_id`.
#[derive(Debug, Clone, Copy)]
pub struct Party<'a> {
    pub address: &'a str,
    /// `None`: a user of another server; their side is checked by their server.
    pub local_id: Option<i64>,
}

impl<'a> Party<'a> {
    pub fn local(user_id: i64, address: &'a str) -> Self {
        Self {
            address,
            local_id: Some(user_id),
        }
    }

    pub fn remote(address: &'a str) -> Self {
        Self {
            address,
            local_id: None,
        }
    }
}

impl UserCtx {
    pub fn party(&self) -> Party<'_> {
        Party::local(self.user_id, &self.address)
    }
}

/// A signed-in user (from a session token).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserCtx {
    pub user_id: i64,
    pub username: String,
    /// Address `name@domain`.
    pub address: String,
    pub session_id: String,
    pub device_id: String,
}

/// Who performs the action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    /// A request without authorization.
    Anonymous,
    /// A user of this server.
    User(UserCtx),
}

/// The set of rules.
#[derive(Debug, Clone, Default)]
pub struct Policy;

impl Policy {
    /// Public information about the server is visible to everyone.
    pub fn can_view_server_info(&self, _actor: &Actor) -> Result<(), ApiError> {
        Ok(())
    }

    /// Whether server `domain` may be contacted (spec 04 §4.6): federation is on, the server is not
    /// blocked and, in the "only allowed" mode, is in the list or trusted.
    pub fn can_federate(&self, config: &Config, domain: &str) -> Result<(), ApiError> {
        let f = &config.federation;
        let domain = domain.to_ascii_lowercase();
        if !f.enabled {
            return Err(forbidden("federation is off on this server"));
        }
        if domain == config.domain {
            return Err(forbidden("this is our own domain"));
        }
        let listed = f.allow.is_empty() || f.allow.contains(&domain) || f.trusted.contains(&domain);
        if f.deny.contains(&domain) || !listed {
            return Err(forbidden("exchange with this server is forbidden"));
        }
        Ok(())
    }

    /// Whether the owner trusts server `domain` (spec 04 §4.8). A blocked one is never trusted.
    pub fn trusts(&self, config: &Config, domain: &str) -> bool {
        let f = &config.federation;
        f.trusted.iter().any(|d| d.eq_ignore_ascii_case(domain))
            && self.can_federate(config, domain).is_ok()
    }

    /// What this server does for server `to`; `None`: for any server.
    pub fn offers(&self, config: &Config, to: Option<&str>) -> Offers {
        let trusted = to.is_some_and(|d| self.trusts(config, d));
        Offers {
            // A home PC is switched off too often to keep other people's copies.
            mirrors: (config.mirrors || trusted)
                && config.federation.enabled
                && config.relay_via.is_none(),
            telegram: (config.telegram_share || trusted) && config.telegram_token.is_some(),
            extensions: config.extensions && config.federation.enabled,
        }
    }

    /// How a user may bring new people to the server. In the invite mode only with one-time
    /// codes: administrators and those who came from them (`can_invite`).
    pub fn invite_right(&self, config: &Config, admin: bool, can_invite: bool) -> InviteRight {
        match config.registration {
            RegistrationMode::Open => InviteRight::Many,
            RegistrationMode::Closed => InviteRight::None,
            RegistrationMode::Invite if admin || can_invite => InviteRight::Once,
            RegistrationMode::Invite => InviteRight::None,
        }
    }

    /// Whether one can register with this invite code. `invited`: it is an invite of a user with
    /// this right, `true` for a one-time one. `first`: there are no accounts yet. The server's own
    /// code is only for the first account, otherwise it could be passed on without end.
    pub fn can_register(
        &self,
        config: &Config,
        invite: Option<&str>,
        invited: Option<(InviteRight, bool)>,
        first: bool,
    ) -> Result<(), ApiError> {
        match config.registration {
            RegistrationMode::Open => Ok(()),
            RegistrationMode::Closed => Err(ApiError::new(
                ErrorCode::Forbidden,
                "registration is closed",
            )),
            RegistrationMode::Invite
                if matches!(
                    invited,
                    Some((InviteRight::Many, _) | (InviteRight::Once, true))
                ) =>
            {
                Ok(())
            }
            RegistrationMode::Invite => {
                let expected = config.invite_code.as_deref().unwrap_or_default().as_bytes();
                let given = invite.unwrap_or_default().trim().as_bytes();
                if first && !expected.is_empty() && bool::from(expected.ct_eq(given)) {
                    Ok(())
                } else {
                    Err(ApiError::new(ErrorCode::Forbidden, "wrong invite code"))
                }
            }
        }
    }

    /// Whether `from` may write to `to` directly, create a direct chat or add them to a group (spec
    /// 03 §3.2).
    ///
    /// Not if either has blocked the other or `to` is deleted. Yes if they are mutual contacts, share a group or `to`
    /// has already written to `from` directly. If one of them is on another server, their half
    /// (blocks, contacts) is checked by that server with the same rule.
    pub fn can_chat(
        &self,
        storage: &Storage,
        from: &Party<'_>,
        to: &Party<'_>,
        dm_room: Option<&str>,
    ) -> Result<(), PolicyError> {
        if from.address == to.address {
            return Ok(());
        }
        self.not_blocked(storage, from, to)?;
        let mut mutual = true;
        for (side, other) in [(from, to), (to, from)] {
            if let Some(id) = side.local_id {
                mutual &= storage.has_contact(id, other.address)?;
            }
        }
        if mutual || storage.share_group(from.address, to.address)? {
            return Ok(());
        }
        if let Some(room) = dm_room
            && storage.has_messages_from(room, to.address)?
        {
            return Ok(());
        }
        Err(forbidden("send a contact request first").into())
    }

    /// Whether `from` may create a direct chat with `to` or write in it: [`Policy::can_chat`], and the
    /// person who gets reports hears everyone of their server (spec 03 §3.2.1).
    pub fn can_write(
        &self,
        config: &Config,
        storage: &Storage,
        from: &Party<'_>,
        to: &Party<'_>,
        dm_room: Option<&str>,
    ) -> Result<(), PolicyError> {
        if config.reports_to.as_deref() == Some(to.address) {
            return self.not_blocked(storage, from, to);
        }
        self.can_chat(storage, from, to, dm_room)
    }

    /// Neither has blocked the other and `to` still exists.
    fn not_blocked(
        &self,
        storage: &Storage,
        from: &Party<'_>,
        to: &Party<'_>,
    ) -> Result<(), PolicyError> {
        if storage.is_deleted(to.address)? {
            return Err(ApiError::new(ErrorCode::Gone, "the account is deleted").into());
        }
        // Each side is checked on its own server: here, those of this server.
        for (side, other) in [(from, to), (to, from)] {
            if let Some(id) = side.local_id
                && storage.is_blocked(id, other.address)?
            {
                return Err(forbidden("the conversation is blocked").into());
            }
        }
        Ok(())
    }

    /// Whether `from` may send to-device messages to `to` (passing room keys): always to oneself,
    /// to others if you share a room. The same rule for own users and for those who came over
    /// federation.
    pub fn can_send_to_device(
        &self,
        storage: &Storage,
        from: &str,
        to: &str,
    ) -> Result<(), PolicyError> {
        if to == from || storage.share_room(from, to)? {
            Ok(())
        } else {
            Err(forbidden("no shared room with the recipient").into())
        }
    }

    /// Whether member `me` may perform an action in a room of kind `kind`. `target` is whom the
    /// action is about (removal, role).
    ///
    /// A room is not visible to a non-member: the answer is `not_found`, not `forbidden`.
    pub fn can_in_room(
        &self,
        kind: RoomKind,
        me: Option<&RoomMember>,
        action: RoomAction,
        target: Option<&RoomMember>,
    ) -> Result<(), ApiError> {
        let me = me
            .filter(|m| m.membership == Membership::Join)
            .ok_or_else(hidden_room)?;
        let group_only = || {
            if kind.is_shared() {
                Ok(())
            } else {
                Err(forbidden("not possible in a direct chat or Saved messages"))
            }
        };
        let at_least = |role: Role| {
            if me.role >= role {
                Ok(())
            } else {
                Err(forbidden("not enough rights"))
            }
        };
        match action {
            RoomAction::View => Ok(()),
            RoomAction::Send if kind == RoomKind::Space => Err(forbidden(
                "a space has no messages of its own, write in its channels",
            )),
            RoomAction::Send => Ok(()),
            // A space and private channels are filled by administrators; open channels follow the
            // space (checked by the api).
            RoomAction::Invite if kind == RoomKind::Space && me.can_invite => Ok(()),
            RoomAction::Invite if matches!(kind, RoomKind::Space | RoomKind::Channel) => {
                at_least(Role::Admin)
            }
            RoomAction::Leave if kind == RoomKind::Channel => {
                Err(forbidden("you leave a channel by leaving the space"))
            }
            RoomAction::Invite | RoomAction::Leave => group_only(),
            RoomAction::Call => match kind {
                RoomKind::Saved => Err(forbidden("there are no calls in Saved messages")),
                RoomKind::Space => Err(forbidden("calls take place in voice channels")),
                _ => Ok(()),
            },
            // In chats any member can pin, in channels only administrators.
            RoomAction::Pin if kind == RoomKind::Channel => at_least(Role::Admin),
            RoomAction::Pin => Ok(()),
            RoomAction::Edit => {
                group_only()?;
                at_least(Role::Admin)
            }
            RoomAction::CreateChannel if kind != RoomKind::Space => {
                Err(forbidden("channels are created only in spaces"))
            }
            RoomAction::CreateChannel if me.can_create_channels => Ok(()),
            RoomAction::CreateChannel => at_least(Role::Admin),
            RoomAction::RedactOthers => {
                group_only()?;
                at_least(Role::Admin)
            }
            RoomAction::Delete => match kind {
                RoomKind::Dm => Ok(()),
                RoomKind::Saved => Err(forbidden("Saved messages cannot be deleted")),
                RoomKind::Channel => at_least(Role::Admin),
                RoomKind::Group | RoomKind::Space => at_least(Role::Owner),
            },
            RoomAction::Mute => {
                group_only()?;
                at_least(Role::Admin)?;
                match target {
                    Some(t) if t.membership == Membership::Join && t.role < me.role => Ok(()),
                    Some(_) => Err(forbidden("they have the same or a higher role")),
                    None => Err(ApiError::new(ErrorCode::NotFound, "no such member")),
                }
            }
            RoomAction::Kick => {
                group_only()?;
                at_least(Role::Admin)?;
                match target {
                    Some(t) if t.membership == Membership::Join && t.role < me.role => Ok(()),
                    Some(t) if t.membership == Membership::Join => Err(forbidden(
                        "a member with the same or a higher role cannot be removed",
                    )),
                    _ => Err(ApiError::new(ErrorCode::NotFound, "no such member")),
                }
            }
            RoomAction::SetRole if kind == RoomKind::Channel => {
                Err(forbidden("roles in a channel are those of the space"))
            }
            RoomAction::SetRole => {
                group_only()?;
                at_least(Role::Owner)?;
                match target {
                    Some(t) if t.membership == Membership::Join && t.user != me.user => Ok(()),
                    Some(t) if t.user == me.user => {
                        Err(forbidden("the owner passes the role to another member"))
                    }
                    _ => Err(ApiError::new(ErrorCode::NotFound, "no such member")),
                }
            }
        }
    }

    /// User profiles are visible to everyone signed in (a profile is public by address, spec 01
    /// §1.5).
    pub fn can_view_profile(&self, actor: &Actor) -> Result<(), ApiError> {
        match actor {
            Actor::User(_) => Ok(()),
            Actor::Anonymous => Err(ApiError::new(ErrorCode::Unauthorized, "sign-in required")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(mode: RegistrationMode, code: Option<&str>) -> Config {
        let mut c = Config::for_tests(std::env::temp_dir());
        c.registration = mode;
        c.invite_code = code.map(str::to_owned);
        c
    }

    #[test]
    fn registration_modes() {
        let p = Policy;
        assert!(
            p.can_register(&config(RegistrationMode::Open, None), None, None, true)
                .is_ok()
        );
        assert!(
            p.can_register(
                &config(RegistrationMode::Closed, None),
                None,
                Some((InviteRight::Many, true)),
                true
            )
            .is_err()
        );
        let invite = config(RegistrationMode::Invite, Some("abc"));
        assert!(p.can_register(&invite, Some("abc"), None, true).is_ok());
        assert!(p.can_register(&invite, Some("abd"), None, true).is_err());
        assert!(p.can_register(&invite, None, None, true).is_err());
        // The server's code is spent by the first account.
        assert!(p.can_register(&invite, Some("abc"), None, false).is_err());
        assert_eq!(p.invite_right(&invite, true, false), InviteRight::Once);
        let by = |right, once| {
            p.can_register(&invite, Some("x"), Some((right, once)), false)
                .is_ok()
        };
        assert!(by(InviteRight::Many, false) && by(InviteRight::Many, true));
        assert!(by(InviteRight::Once, true) && !by(InviteRight::Once, false));
        assert!(!by(InviteRight::None, true) && !by(InviteRight::None, false));
    }

    fn member(user: &str, role: Role) -> RoomMember {
        RoomMember {
            user: user.into(),
            role,
            membership: Membership::Join,
            can_invite: false,
            can_create_channels: false,
        }
    }

    #[test]
    fn room_roles() {
        let p = Policy;
        let owner = member("o@a", Role::Owner);
        let admin = member("a@a", Role::Admin);
        let user = member("m@a", Role::Member);
        let g = RoomKind::Group;
        let kick =
            |me: &RoomMember, t: &RoomMember| p.can_in_room(g, Some(me), RoomAction::Kick, Some(t));
        assert!(kick(&owner, &admin).is_ok());
        assert!(kick(&admin, &user).is_ok());
        assert!(kick(&admin, &owner).is_err());
        assert!(kick(&admin, &admin).is_err());
        assert!(kick(&user, &user).is_err());
        assert!(
            p.can_in_room(g, Some(&user), RoomAction::Edit, None)
                .is_err()
        );
        assert!(
            p.can_in_room(g, Some(&admin), RoomAction::Edit, None)
                .is_ok()
        );
        assert!(
            p.can_in_room(g, Some(&admin), RoomAction::SetRole, Some(&user))
                .is_err()
        );
        assert!(
            p.can_in_room(g, Some(&owner), RoomAction::SetRole, Some(&user))
                .is_ok()
        );
        assert!(
            p.can_in_room(RoomKind::Dm, Some(&owner), RoomAction::Invite, None)
                .is_err()
        );
        let act = |kind, me: &RoomMember, a| p.can_in_room(kind, Some(me), a, Some(&user));
        assert!(
            act(g, &admin, RoomAction::Mute).is_ok() && act(g, &user, RoomAction::Mute).is_err()
        );
        assert!(
            act(g, &owner, RoomAction::Delete).is_ok()
                && act(g, &admin, RoomAction::Delete).is_err()
        );
        assert!(act(RoomKind::Channel, &admin, RoomAction::Delete).is_ok());
        let trusted = RoomMember {
            can_invite: true,
            ..user.clone()
        };
        assert!(act(RoomKind::Space, &user, RoomAction::Invite).is_err());
        assert!(act(RoomKind::Space, &trusted, RoomAction::Invite).is_ok());
        let builder = RoomMember {
            can_create_channels: true,
            ..user.clone()
        };
        let create = |me: &RoomMember| act(RoomKind::Space, me, RoomAction::CreateChannel);
        assert!(create(&admin).is_ok() && create(&builder).is_ok());
        assert!(create(&user).is_err() && create(&trusted).is_err());
        assert!(act(RoomKind::Space, &builder, RoomAction::Edit).is_err());
        let left = RoomMember {
            membership: Membership::Leave,
            ..user.clone()
        };
        let err = p
            .can_in_room(g, Some(&left), RoomAction::View, None)
            .expect_err("hidden");
        assert_eq!(err.code, ErrorCode::NotFound);
    }
}
