import React, { useState } from "react";
import { Target, User } from "lucide-react";
import { getHarnessMeta } from "../../harnesses";
import type { HarnessKind } from "../../types";
import type { PeerIdentityProps } from "./index";

export interface PeerAvatarProps {
  peerId: string;
  harnessKind?: HarnessKind | null;
  avatarUrl?: string;
  size?: number;
  isHuman?: boolean;
}

const HARNESS_MONOGRAM: Record<HarnessKind, string> = {
  antigravity: "AG",
  dsh_desktop: "DS",
  chatgpt: "CG",
  claude: "CL",
  grok: "GB",
  codebuddy_cn: "CN",
  zcode: "ZC",
  qoder: "QD",
  kimi: "KM",
  remote: "RM",
  cloud: "CP",
};

export const PeerAvatar: React.FC<PeerAvatarProps> = props => (
  <Avatar key={props.avatarUrl} {...props} />
);

function Avatar({
  peerId,
  harnessKind,
  avatarUrl,
  size = 32,
  isHuman = false,
}: PeerAvatarProps) {
  const [imgFailed, setImgFailed] = useState(false);

  if (avatarUrl && !imgFailed) {
    return (
      <span
        className={`peer-avatar has-img ${isHuman ? "human" : ""}`}
        style={{ width: size, height: size }}
        title={peerId}
      >
        <img
          src={avatarUrl}
          alt={peerId}
          className="peer-avatar-img"
          onError={() => setImgFailed(true)}
        />
      </span>
    );
  }

  if (isHuman) {
    return (
      <span
        className="peer-avatar human"
        style={{ width: size, height: size }}
        title={peerId}
        aria-hidden="true"
      >
        <User size={Math.max(11, Math.round(size * 0.56))} />
      </span>
    );
  }

  if (peerId === "flock-goal") {
    return (
      <span
        className="peer-avatar tone-accent"
        style={{ width: size, height: size }}
        title="Flock Goal"
        aria-hidden="true"
      >
        <Target size={Math.max(11, Math.round(size * 0.56))} />
      </span>
    );
  }

  const meta = getHarnessMeta(harnessKind ?? peerId);
  const monogram =
    meta.kind !== "remote"
      ? HARNESS_MONOGRAM[meta.kind]
      : peerId.replace(/^@/, "").slice(0, 2).toUpperCase() || "AI";

  return (
    <span
      className={`peer-avatar tone-${meta.tone}`}
      style={{
        width: size,
        height: size,
        fontSize: Math.max(9, Math.round(size * 0.36)),
      }}
      title={peerId}
      aria-hidden="true"
    >
      {monogram}
    </span>
  );
}

export function PeerIdentity({ name, detail, ...avatar }: PeerIdentityProps) {
  return (
    <span className="ui-peer">
      <span aria-hidden="true"><PeerAvatar {...avatar} /></span>
      <span className="ui-peer-text">
        <strong>{name ?? avatar.peerId}</strong>
        {detail != null && <span>{detail}</span>}
      </span>
    </span>
  );
}
