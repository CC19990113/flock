import { useMemo } from "react";
import { FileCode2, RotateCcw, Sparkles, Trash2 } from "lucide-react";
import { formatDateTime } from "../../api";
import { Badge, Button } from "../../components/ui";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import type { LegacyPageProps } from "../../runtime";
import { AssetList, PeerToggleMatrix, type AssetRow } from "../assets/catalog/view";
import { SourceInfo } from "./SkillForm";
import { SkillsWorkspace, type SkillCatalogProps } from "./SkillsWorkspace";
import { adoptSkill, editSkill, switchPeer } from "./model/changes";
import styles from "./skills.module.css";

export function SkillCatalog({ overview, busy, disabled, peerAvatars, open }: SkillCatalogProps) {
  const { t, resolvedLocale } = usePreferences();
  const s = t.skills;
  const snapshot = useMemo(() => ({ kind: "skill" as const, overview }), [overview]);

  function actions(row: AssetRow) {
    if (row.kind !== "skill") return null;
    if (!row.managed) {
      const group = row.data;
      return (
        <Button variant="primary" disabled={disabled || group.locked || !group.instances.length}
          onClick={() => open(adoptSkill(group))}>
          <Sparkles size={16} aria-hidden />{s.adoptBtn}
        </Button>
      );
    }
    const skill = row.data;
    return (
      <div className={styles.stack}>
        <div className={styles.line}>
          <Button variant="primary" disabled={disabled} onClick={() => open(editSkill(skill))}>
            <FileCode2 size={16} aria-hidden />{s.editSkillMd}
          </Button>
          {skill.stashed_harnesses.length > 0 && (
            <Button disabled={disabled} onClick={() => open({ kind: "rollback", id: skill.id })}>
              <RotateCcw size={16} aria-hidden />{s.rollback}
            </Button>
          )}
          <Button variant="danger" disabled={disabled} onClick={() => open({ kind: "delete", id: skill.id })}>
            <Trash2 size={16} aria-hidden />{s.deleteBtn}
          </Button>
        </div>
        <strong>{s.peerAccessLabel}</strong>
        <PeerToggleMatrix t={t} enabledPeers={skill.enabled_peers} peerAvatars={peerAvatars}
          disabled={disabled} compact onToggle={peer => open(switchPeer(skill, peer))} />
      </div>
    );
  }

  function detail(row: AssetRow) {
    if (row.kind !== "skill") return null;
    if (!row.managed) {
      return (
        <div className={styles.stack}>
          <strong>{s.colMeta}</strong>
          {row.data.instances.map(item => (
            <SourceInfo key={JSON.stringify([item.harness, item.path])} item={item} />
          ))}
        </div>
      );
    }
    const skill = row.data;
    return (
      <div className={styles.stack}>
        <strong>{s.colMeta}</strong>
        <div className={styles.line}>
          <Badge>{fmt(skill.file_count === 1 ? s.fileCountSingular : s.fileCount, { count: skill.file_count })}</Badge>
          {skill.stashed_harnesses.length > 0 && (
            <Badge tone="info">{fmt(s.stashedBadge, { count: skill.stashed_harnesses.length })}</Badge>
          )}
        </div>
        {skill.updated_at > 0 && <span className={styles.note}>{formatDateTime(skill.updated_at, resolvedLocale)}</span>}
        {skill.source_origin && <code>{fmt(s.sourceOriginLabel, { origin: skill.source_origin })}</code>}
        {skill.stashed_harnesses.length > 0 && <code>{skill.stashed_harnesses.join(", ")}</code>}
      </div>
    );
  }

  return (
    <div className={styles.catalog}>
      <AssetList snapshot={snapshot} peerAvatars={peerAvatars} busy={busy}
        renderActions={actions} renderDetail={detail} empty={s.managedEmptyDesc} />
    </div>
  );
}

export function SkillsPage(props: LegacyPageProps["skills"]) {
  return <SkillsWorkspace {...props} className={`page-scroll ${styles.workspace}`} Catalog={SkillCatalog} />;
}
