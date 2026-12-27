import {atomicWrite, ensureDir, local, pretty} from '../core/workspace.mjs';
import {federationPlan} from '../core/flock.mjs';
import {publicOrigin, SECURITY} from '../config/schema.mjs';

export function cloudBundle(origin) {
  const url = publicOrigin(origin);
  const id = 'flock-bridge-cloud';
  return {
    schemaVersion: 1, kind: 'cloud_pull_review_template', deployable: false,
    requiresManualReview: true, baseUrl: url, security: SECURITY,
    federation: federationPlan(url),
    peer: {
      id, display_name: 'Flock Bridge Cloud', aliases: [], harness_kind: 'cloud',
      capabilities: ['chat'], endpoint: {kind: 'cloud_pull', node_id: id},
      permissions: {
        can_be_called: true, can_initiate: true, allowed_callers: ['replace-with-one-approved-local-peer'],
        // Flock counts an approved local agent's request as hop 1 and the
        // CloudPull reply as hop 2. Its queue checks both peers' ceilings.
        allow_new_session: false, allow_reuse_session: true, max_autonomous_hops: 2,
        elicitation_policy: 'deny_all', skip_permissions: false,
      },
    },
    grant: {node_id: id, scopes: ['cloud:inbox', 'cloud:reply']},
    routes: {
      poll: 'GET /api/v1/federation/inbox?target_peer=' + id + '&wait_ms=25000&limit=1',
      acknowledge: 'POST /api/v1/federation/inbox/ack',
      reply: 'POST /api/v1/federation/reply',
    },
    manual: [
      'Review URL, peer ID uniqueness, the host allowlist and current settings in the local Flock console. Never replace an existing peer.',
      'Select one approved local caller and an existing test room. Two hops cover one agent request and reply. Keep workspace and command access disabled.',
      'Privately bind a fresh grant to this node with only the two listed scopes. Do not use the broader cloud-peer preset.',
      'Opt in only that room. Send one harmless test from the host. Acknowledge accepted deliveries and reply in the existing session.',
      'For rollback remove only this room opt-in, revoke this grant and undo this peer and URL change after checking ownership.',
    ],
  };
}

export function writeBundle(origin) {
  const plan = cloudBundle(origin);
  ensureDir('state/plans');
  const relative = 'state/plans/cloud-peer.review.json';
  atomicWrite(relative, pretty(plan), {exclusive: true});
  return local(relative);
}
