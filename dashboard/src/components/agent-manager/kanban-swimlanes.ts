import type { KanbanCard } from "../../types";

/**
 * Swimlane grouping for the kanban board.
 *
 * The board already had assignee/department *filters*, which narrow to one value
 * and hide the rest. Filters cannot answer "who is working on what right now"
 * because you can only look at one person at a time. Swimlanes keep the same
 * status columns but split them into horizontal rows so every group is visible
 * at once.
 *
 * `none` preserves the previous single-grid rendering, so the default board is
 * unchanged and grouping is opt-in.
 */
export type SwimlaneAxis = "none" | "assignee" | "department" | "topic";

export const SWIMLANE_AXES: readonly SwimlaneAxis[] = [
  "none",
  "assignee",
  "department",
  "topic",
] as const;

export function isSwimlaneAxis(value: unknown): value is SwimlaneAxis {
  return typeof value === "string" && (SWIMLANE_AXES as readonly string[]).includes(value);
}

export interface SwimlaneGroup {
  /** Stable key for React and for persisting collapse state. */
  key: string;
  labelKo: string;
  labelEn: string;
  cards: KanbanCard[];
}

export interface SwimlaneContext {
  /** Display name for an agent id (falls back to the raw id upstream). */
  getAgentLabel: (agentId: string | null | undefined) => string;
  /** Department id for an agent id, when known. */
  getAgentDepartment?: (agentId: string | null | undefined) => string | null;
  /** Display name for a department id. */
  getDepartmentLabel?: (departmentId: string) => string;
}

/** Sorts last regardless of locale so the catch-all lane stays at the bottom. */
const UNASSIGNED_KEY = "\u{10FFFF}unassigned";

interface RawBucket {
  key: string;
  labelKo: string;
  labelEn: string;
  cards: KanbanCard[];
  sortKey: string;
}

function bucketFor(
  card: KanbanCard,
  axis: Exclude<SwimlaneAxis, "none">,
  context: SwimlaneContext,
): { key: string; labelKo: string; labelEn: string; sortKey: string } {
  if (axis === "assignee") {
    const agentId = card.assignee_agent_id;
    if (!agentId) {
      return { key: UNASSIGNED_KEY, labelKo: "담당자 없음", labelEn: "Unassigned", sortKey: UNASSIGNED_KEY };
    }
    const label = context.getAgentLabel(agentId);
    return { key: `agent:${agentId}`, labelKo: label, labelEn: label, sortKey: label.toLowerCase() };
  }

  if (axis === "department") {
    const deptId = context.getAgentDepartment?.(card.assignee_agent_id) ?? null;
    if (!deptId) {
      return { key: UNASSIGNED_KEY, labelKo: "부서 미지정", labelEn: "No department", sortKey: UNASSIGNED_KEY };
    }
    const label = context.getDepartmentLabel?.(deptId) ?? deptId;
    return { key: `dept:${deptId}`, labelKo: label, labelEn: label, sortKey: label.toLowerCase() };
  }

  // axis === "topic"
  const topic = card.topic?.trim();
  if (!topic) {
    return { key: UNASSIGNED_KEY, labelKo: "주제 없음", labelEn: "No topic", sortKey: UNASSIGNED_KEY };
  }
  return { key: `topic:${topic}`, labelKo: topic, labelEn: topic, sortKey: topic.toLowerCase() };
}

/**
 * Groups cards into swimlanes. Returns a single implicit lane for `none` so the
 * caller can render one code path either way.
 *
 * Card order within a lane is preserved from the input, which is already sorted
 * by the board model (parent-before-child, then sort_order).
 */
export function buildSwimlanes(
  cards: readonly KanbanCard[],
  axis: SwimlaneAxis,
  context: SwimlaneContext,
): SwimlaneGroup[] {
  if (axis === "none") {
    return [{ key: "all", labelKo: "전체", labelEn: "All", cards: [...cards] }];
  }

  const buckets = new Map<string, RawBucket>();
  for (const card of cards) {
    const bucket = bucketFor(card, axis, context);
    const existing = buckets.get(bucket.key);
    if (existing) {
      existing.cards.push(card);
    } else {
      buckets.set(bucket.key, { ...bucket, cards: [card] });
    }
  }

  return [...buckets.values()]
    .sort((a, b) => {
      // Catch-all lane always last; otherwise alphabetical by display label.
      if (a.key === UNASSIGNED_KEY) return 1;
      if (b.key === UNASSIGNED_KEY) return -1;
      return a.sortKey.localeCompare(b.sortKey);
    })
    .map(({ key, labelKo, labelEn, cards: laneCards }) => ({ key, labelKo, labelEn, cards: laneCards }));
}

/** Distinct topics present in a card set, for populating a topic picker. */
export function collectTopics(cards: readonly KanbanCard[]): string[] {
  const seen = new Set<string>();
  for (const card of cards) {
    const topic = card.topic?.trim();
    if (topic) seen.add(topic);
  }
  return [...seen].sort((a, b) => a.toLowerCase().localeCompare(b.toLowerCase()));
}
