import React, { useState } from "react";
import { Target, User } from "lucide-react";
import antigravityAvatar from "../../assets/harnesses/antigravity.png";
import chatgptAvatar from "../../assets/harnesses/chatgpt.png";
import claudeAvatar from "../../assets/harnesses/claude.png";
import codebuddyAvatar from "../../assets/harnesses/codebuddy.png";
import dshAvatar from "../../assets/harnesses/dsh.png";
import grokAvatar from "../../assets/harnesses/grok.png";
import kimiAvatar from "../../assets/harnesses/kimi.png";
import qoderAvatar from "../../assets/harnesses/qoder.png";
import zcodeAvatar from "../../assets/harnesses/zcode.png";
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

const HARNESS_AVATAR: Partial<Record<HarnessKind, string>> = {
  antigravity: antigravityAvatar,
  dsh_desktop: dshAvatar,
  chatgpt: chatgptAvatar,
  claude: claudeAvatar,
  grok: grokAvatar,
  codebuddy_cn: codebuddyAvatar,
  zcode: zcodeAvatar,
  qoder: qoderAvatar,
  kimi: kimiAvatar,
};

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

export const PeerAvatar: React.FC<PeerAvatarProps> = (props) => (
  <Avatar
    key={`${props.avatarUrl ?? ""}|${props.harnessKind ?? ""}|${props.peerId}|${props.isHuman ? "1" : "0"}`}
    {...props}
  />
);

function Avatar({
  peerId,
  harnessKind,
  avatarUrl,
  size = 32,
  isHuman = false,
}: PeerAvatarProps) {
  const [imgFailed, setImgFailed] = useState(false);
  const [bundledFailed, setBundledFailed] = useState(false);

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
          draggable={false}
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

  const primaryMeta = getHarnessMeta(harnessKind ?? peerId);
  const meta =
    primaryMeta.kind === "remote" && harnessKind != null
      ? getHarnessMeta(peerId)
      : primaryMeta;
  const bundledAvatar = HARNESS_AVATAR[meta.kind];

  if (bundledAvatar && !bundledFailed) {
    return (
      <span
        className="peer-avatar has-img"
        style={{ width: size, height: size }}
        title={peerId}
        aria-hidden="true"
      >
        <img
          src={bundledAvatar}
          alt={peerId}
          className="peer-avatar-img"
          draggable={false}
          onError={() => setBundledFailed(true)}
        />
      </span>
    );
  }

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
