//! On-demand, room-scoped context for a single resolved recipient.

use crate::{ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, SessionStrategy};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MemberKey {
    pub room_id: String,
    pub peer_id: String,
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberCursor {
    pub member: MemberKey,
    pub after_message_id: String,
}

/// The caller supplies only messages this recipient is authorized to read.
/// History is in room order, strictly after the given cursor and before the request.
pub struct AuthorizedContext {
    pub original: ChatMessage,
    /// Includes the direct request's reply_to parent unless it is the original.
    pub references: Vec<ChatMessage>,
    pub history: Vec<ChatMessage>,
}

#[derive(Debug, thiserror::Error)]
pub enum ContextError {
    #[error("byte budget cannot hold required messages and any necessary omission marker")]
    BudgetTooSmall,
    #[error("context does not match the room, request or member cursor")]
    InvalidScope,
    #[error(transparent)]
    Source(#[from] FlockError),
}

#[derive(Debug)]
pub struct PreparedContext {
    text: String,
    delivery_id: String,
    from_peer: String,
    previous: Option<MemberCursor>,
    next: MemberCursor,
}

impl PreparedContext {
    pub fn text(&self) -> &str {
        &self.text
    }
}

fn addressed_to(member: &MemberKey, delivery: &DeliveryRecord) -> bool {
    !member.room_id.trim().is_empty()
        && !member.peer_id.trim().is_empty()
        && !member.session_id.trim().is_empty()
        && delivery.room_id == member.room_id
        && delivery.target_peer == member.peer_id
        && delivery.target_session.as_ref() == Some(&member.session_id)
        && !matches!(&delivery.session_strategy,
            SessionStrategy::Existing { session_id, .. } if session_id != &member.session_id)
}

/// A resolved, addressed delivery is the authority. Never infer recipients
/// from mentions in text or from membership in the room.
///
/// Returns `Ok(None)` without reading history for observers, stale deliveries
/// and requests already at the cursor. The source must use room order to
/// verify that the request follows the supplied anchor, including ties in time.
/// The byte limit covers the full rendered text, including attribution.
pub fn build_for_member(
    member: &MemberKey,
    delivery: &DeliveryRecord,
    direct: &ChatMessage,
    cursor: Option<&MemberCursor>,
    budget_bytes: usize,
    authorized_context: impl FnOnce(Option<&str>) -> crate::Result<AuthorizedContext>,
) -> Result<Option<PreparedContext>, ContextError> {
    if !addressed_to(member, delivery)
        || !(delivery.status.is_pending() || delivery.status == DeliveryStatus::Dispatched)
    {
        return Ok(None);
    }
    if delivery.id.trim().is_empty()
        || direct.id.trim().is_empty()
        || delivery.message_id != direct.id
        || direct.room_id != member.room_id
        || delivery.from_peer != direct.from_peer
        || direct
            .reply_to
            .as_ref()
            .is_some_and(|id| id.trim().is_empty() || id == &direct.id)
        || cursor.is_some_and(|c| c.member != *member || c.after_message_id.trim().is_empty())
    {
        return Err(ContextError::InvalidScope);
    }
    let after = cursor.map(|c| c.after_message_id.as_str());
    if after == Some(direct.id.as_str()) {
        return Ok(None);
    }
    let context = authorized_context(after)?;
    let text = render(direct, &context, budget_bytes)?;
    Ok(Some(PreparedContext {
        text,
        delivery_id: delivery.id.clone(),
        from_peer: delivery.from_peer.clone(),
        previous: cursor.cloned(),
        next: MemberCursor {
            member: member.clone(),
            after_message_id: direct.id.clone(),
        },
    }))
}

/// Propose a cursor change only after confirmed delivery of this exact request.
/// Persist it with a compare-and-set against `current` to fence concurrent receipts.
pub fn advance_if_delivered(
    current: Option<&MemberCursor>,
    prepared: &PreparedContext,
    receipt: &DeliveryRecord,
) -> Option<MemberCursor> {
    (current == prepared.previous.as_ref()
        && receipt.status == DeliveryStatus::Delivered
        && receipt.delivered_at.is_some()
        && receipt.id == prepared.delivery_id
        && receipt.from_peer == prepared.from_peer
        && receipt.message_id == prepared.next.after_message_id
        && addressed_to(&prepared.next.member, receipt))
    .then(|| prepared.next.clone())
}

fn fields<'a>(label: &'a str, message: &'a ChatMessage) -> [&'a str; 9] {
    [
        "[",
        label,
        " ",
        &message.id,
        " ",
        &message.from_peer,
        "]\n",
        &message.content,
        "\n",
    ]
}

fn render(
    direct: &ChatMessage,
    context: &AuthorizedContext,
    budget: usize,
) -> Result<String, ContextError> {
    const OMITTED: &str = "[earlier history omitted]\n";
    if let Some(parent) = &direct.reply_to
        && parent != &context.original.id
        && !context.references.iter().any(|m| &m.id == parent)
    {
        return Err(ContextError::InvalidScope);
    }
    let mut seen = HashMap::new();
    let mut text = String::new();
    let mut history = Vec::new();
    let original_label = if context.original.id == direct.id {
        "Original request"
    } else {
        "Original"
    };
    let pinned = [
        (Some(original_label), &context.original),
        (Some("Request"), direct),
    ]
    .into_iter()
    .chain(context.references.iter().map(|m| (Some("Reference"), m)));
    for (label, message) in pinned.chain(context.history.iter().map(|m| (None, m))) {
        if message.room_id != direct.room_id || message.id.trim().is_empty() {
            return Err(ContextError::InvalidScope);
        }
        if let Some(previous) = seen.insert(&message.id, message) {
            if previous != message {
                return Err(ContextError::InvalidScope);
            }
            continue;
        }
        let parts = fields(label.unwrap_or("History"), message);
        let bytes = parts.iter().map(|s| s.len()).sum::<usize>();
        if label.is_none() {
            history.push((bytes, message));
        } else {
            if bytes > budget - text.len() {
                return Err(ContextError::BudgetTooSmall);
            }
            text.extend(parts);
        }
    }

    // Keep whole messages. If they don't all fit, reserve space for the
    // marker and retain the newest contiguous suffix in the store's order.
    let mut remaining = budget - text.len();
    if history.iter().map(|(bytes, _)| bytes).sum::<usize>() > remaining {
        remaining = remaining
            .checked_sub(OMITTED.len())
            .ok_or(ContextError::BudgetTooSmall)?;
        text.push_str(OMITTED);
    }
    let mut start = history.len();
    for (bytes, _) in history.iter().rev() {
        if *bytes > remaining {
            break;
        }
        remaining -= bytes;
        start -= 1;
    }
    for (_, message) in &history[start..] {
        text.extend(fields("History", message));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(id: &str, content: &str) -> ChatMessage {
        serde_json::from_value(json!({
            "id": id, "room_id": "room", "from_peer": "human",
            "content": content, "created_at": 123
        }))
        .unwrap()
    }

    fn member() -> MemberKey {
        MemberKey {
            room_id: "room".into(),
            peer_id: "worker".into(),
            session_id: "s2".into(),
        }
    }

    fn delivery() -> DeliveryRecord {
        serde_json::from_value(json!({
            "id": "delivery", "message_id": "ask", "room_id": "room", "from_peer": "human",
            "target_peer": "worker", "target_session": "s2",
            "session_strategy": {"kind": "existing", "session_id": "s2"},
            "status": "queued", "created_at": 123, "updated_at": 123
        }))
        .unwrap()
    }

    fn source() -> AuthorizedContext {
        AuthorizedContext {
            original: message("root", "原始问题"),
            references: vec![message("ref", "cited fact")],
            history: vec![],
        }
    }

    #[test]
    fn only_the_resolved_recipient_loads_context() {
        let ask = message("ask", "@observer check this");
        let mut loads = 0;
        let mut prepare = |key: &MemberKey, route: &DeliveryRecord| {
            build_for_member(key, route, &ask, None, 1024, |_| {
                loads += 1;
                Ok(source())
            })
            .unwrap()
        };
        for other in [
            MemberKey {
                peer_id: "observer".into(),
                ..member()
            },
            MemberKey {
                session_id: "s1".into(),
                ..member()
            },
            MemberKey {
                room_id: "elsewhere".into(),
                ..member()
            },
        ] {
            assert!(prepare(&other, &delivery()).is_none());
        }
        let mut unresolved = delivery();
        unresolved.target_session = None;
        assert!(prepare(&member(), &unresolved).is_none());
        let wrong_route = DeliveryRecord {
            session_strategy: SessionStrategy::Existing {
                session_id: "s1".into(),
                fallback_to_new: false,
            },
            ..delivery()
        };
        assert!(prepare(&member(), &wrong_route).is_none());
        let prepared = prepare(&member(), &delivery()).unwrap();
        assert!(prepared.text().contains(&ask.content));
        assert_eq!(loads, 1);
    }

    #[test]
    fn stale_routes_and_invalid_anchors_never_read_history() {
        let ask = message("ask", "request");
        fn never_load(_: Option<&str>) -> crate::Result<AuthorizedContext> {
            panic!("unexpected load")
        }
        for status in [
            DeliveryStatus::Failed,
            DeliveryStatus::Cancelled,
            DeliveryStatus::Delivered,
            DeliveryStatus::RemoteWaiting,
        ] {
            let route = DeliveryRecord {
                status,
                ..delivery()
            };
            assert!(
                build_for_member(&member(), &route, &ask, None, 1024, never_load)
                    .unwrap()
                    .is_none()
            );
        }
        for invalid in [
            message("wrong", "request"),
            ChatMessage {
                reply_to: Some(ask.id.clone()),
                ..ask.clone()
            },
            ChatMessage {
                room_id: "elsewhere".into(),
                ..ask.clone()
            },
            ChatMessage {
                from_peer: "someone".into(),
                ..ask.clone()
            },
        ] {
            assert!(matches!(
                build_for_member(&member(), &delivery(), &invalid, None, 1024, never_load),
                Err(ContextError::InvalidScope)
            ));
        }
        let stale = MemberCursor {
            member: MemberKey {
                session_id: "old".into(),
                ..member()
            },
            after_message_id: "cut".into(),
        };
        assert!(matches!(
            build_for_member(&member(), &delivery(), &ask, Some(&stale), 1024, never_load),
            Err(ContextError::InvalidScope)
        ));
        let current = MemberCursor {
            member: member(),
            after_message_id: ask.id.clone(),
        };
        assert!(
            build_for_member(
                &member(),
                &delivery(),
                &ask,
                Some(&current),
                1024,
                never_load
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn a_failed_source_can_be_retried_from_the_same_start() {
        let ask = message("ask", "one message");
        let failure = build_for_member(&member(), &delivery(), &ask, None, 1024, |_| {
            Err(FlockError::PermissionDenied("history".into()))
        });
        assert!(matches!(
            failure,
            Err(ContextError::Source(FlockError::PermissionDenied(_)))
        ));
        let prepared = build_for_member(&member(), &delivery(), &ask, None, 1024, |after| {
            assert!(after.is_none());
            Ok(AuthorizedContext {
                original: ask.clone(),
                references: vec![],
                history: vec![],
            })
        })
        .unwrap()
        .unwrap();
        assert_eq!(prepared.text().matches("one message").count(), 1);
        let receipt = DeliveryRecord {
            status: DeliveryStatus::Delivered,
            delivered_at: Some(123),
            ..delivery()
        };
        assert_eq!(
            advance_if_delivered(None, &prepared, &receipt)
                .unwrap()
                .after_message_id,
            "ask"
        );
    }

    #[test]
    fn only_a_matching_stamped_delivery_advances_once() {
        let before = MemberCursor {
            member: member(),
            after_message_id: "previous".into(),
        };
        let prepared = build_for_member(
            &member(),
            &delivery(),
            &message("ask", "go"),
            Some(&before),
            1024,
            |_| Ok(source()),
        )
        .unwrap()
        .unwrap();
        let success = DeliveryRecord {
            status: DeliveryStatus::Delivered,
            delivered_at: Some(124),
            ..delivery()
        };
        let advance = |row: &DeliveryRecord| advance_if_delivered(Some(&before), &prepared, row);
        for status in [
            DeliveryStatus::Queued,
            DeliveryStatus::WaitingIdle,
            DeliveryStatus::Debouncing,
            DeliveryStatus::Dispatched,
            DeliveryStatus::RemoteWaiting,
            DeliveryStatus::Failed,
            DeliveryStatus::Cancelled,
        ] {
            assert!(
                advance(&DeliveryRecord {
                    status,
                    ..success.clone()
                })
                .is_none()
            );
        }
        for invalid in [
            DeliveryRecord {
                from_peer: "unrelated".into(),
                ..success.clone()
            },
            DeliveryRecord {
                delivered_at: None,
                ..success.clone()
            },
            DeliveryRecord {
                id: "sibling".into(),
                ..success.clone()
            },
            DeliveryRecord {
                room_id: "foreign".into(),
                ..success.clone()
            },
            DeliveryRecord {
                message_id: "other".into(),
                ..success.clone()
            },
            DeliveryRecord {
                target_peer: "observer".into(),
                ..success.clone()
            },
            DeliveryRecord {
                target_session: Some("s1".into()),
                ..success.clone()
            },
            DeliveryRecord {
                target_session: None,
                ..success.clone()
            },
        ] {
            assert!(advance(&invalid).is_none());
        }
        assert!(advance_if_delivered(None, &prepared, &success).is_none());
        let after = advance(&success).unwrap();
        assert_eq!(after.member, member());
        assert_eq!(after.after_message_id, "ask");
        assert!(advance_if_delivered(Some(&after), &prepared, &success).is_none());
        let newer = MemberCursor {
            member: member(),
            after_message_id: "newer".into(),
        };
        assert!(advance_if_delivered(Some(&newer), &prepared, &success).is_none());
    }

    #[test]
    fn refuses_missing_references_conflicting_ids_and_foreign_messages() {
        let mut ask = message("ask", "read parent");
        ask.reply_to = Some("ref".into());
        for invalid in 0..5 {
            let result = build_for_member(&member(), &delivery(), &ask, None, 1024, |_| {
                let mut context = source();
                match invalid {
                    0 => context.original.room_id = "other".into(),
                    1 => context.references[0].room_id = "other".into(),
                    2 => context.history.push(ChatMessage {
                        room_id: "other".into(),
                        ..message("x", "foreign")
                    }),
                    3 => context.history.push(message("root", "conflicting version")),
                    _ => context.history.append(&mut context.references),
                }
                Ok(context)
            });
            assert!(
                matches!(result, Err(ContextError::InvalidScope)),
                "case {invalid}"
            );
        }
    }

    #[test]
    fn counts_utf8_framing_and_omission_bytes_and_keeps_a_chronological_suffix() {
        let ask = message("ask", "请审查 🦀");
        let build = |budget, count| {
            build_for_member(&member(), &delivery(), &ask, None, budget, |_| {
                let mut context = source();
                context.history = vec![
                    message("z", &"早".repeat(100)),
                    message("b", "先到 🌍"),
                    message("a", "后到 🧩"),
                ]
                .into_iter()
                .take(count)
                .collect();
                Ok(context)
            })
            .map(Option::unwrap)
        };
        let required = build(1024, 0).unwrap().text().len();
        let full = build(1024, 3).unwrap().text().len();
        assert!(matches!(
            build(required - 1, 0),
            Err(ContextError::BudgetTooSmall)
        ));
        assert_eq!(build(required, 0).unwrap().text().len(), required);
        assert!(matches!(
            build(required, 3),
            Err(ContextError::BudgetTooSmall)
        ));
        let trimmed = build(full - 1, 3).unwrap();
        let text = trimmed.text();
        assert!(text.len() < full);
        assert!(text.contains("[earlier history omitted]"));
        assert!(!text.contains('早'));
        assert!(text.find("先到 🌍").unwrap() < text.find("后到 🧩").unwrap());
        for mandatory in ["原始问题", "请审查 🦀", "cited fact"] {
            assert!(text.contains(mandatory));
        }
        assert_eq!(build(text.len(), 3).unwrap().text(), text);
        let smaller = build(text.len() - 1, 3).unwrap();
        assert!(!smaller.text().contains("先到"));
        assert!(smaller.text().contains("后到 🧩"));
        assert_eq!(build(full, 3).unwrap().text().len(), full);
        assert!(!build(full, 3).unwrap().text().contains("omitted"));
    }

    #[test]
    fn pins_the_original_request_and_citations_even_across_the_cursor() {
        let cursor = MemberCursor {
            member: member(),
            after_message_id: "cut".into(),
        };
        let mut ask = message("ask", "review this");
        ask.reply_to = Some("ref".into());
        let prepared =
            build_for_member(&member(), &delivery(), &ask, Some(&cursor), 1024, |after| {
                assert_eq!(after, Some("cut"));
                let mut context = source();
                context.references.push(context.original.clone());
                context.history = vec![
                    context.references[0].clone(),
                    message("later", "new detail"),
                ];
                Ok(context)
            })
            .unwrap()
            .unwrap();
        for content in ["原始问题", "review this", "cited fact", "new detail"] {
            assert_eq!(prepared.text().matches(content).count(), 1);
        }
        assert!(prepared.text().contains("ref"));
    }
}
