import { describe, expect, it } from "vitest";
import type { KanbanCard } from "../../types";
import { buildSwimlanes, collectTopics, isSwimlaneAxis } from "./kanban-swimlanes";

function card(overrides: Partial<KanbanCard> & { id: string }): KanbanCard {
  return {
    title: `card ${overrides.id}`,
    description: null,
    status: "backlog",
    github_repo: null,
    owner_agent_id: null,
    requester_agent_id: null,
    assignee_agent_id: null,
    parent_card_id: null,
    latest_dispatch_id: null,
    sort_order: 0,
    priority: "medium",
    depth: 0,
    blocked_reason: null,
    review_notes: null,
    github_issue_number: null,
    github_issue_url: null,
    metadata_json: null,
    pipeline_stage_id: null,
    review_status: null,
    created_at: "2026-07-27T00:00:00Z",
    updated_at: "2026-07-27T00:00:00Z",
    started_at: null,
    requested_at: null,
    completed_at: null,
    ...overrides,
  } as KanbanCard;
}

const context = {
  getAgentLabel: (id: string | null | undefined) => (id ? `Agent ${id.toUpperCase()}` : "none"),
  getAgentDepartment: (id: string | null | undefined) => (id === "a1" ? "eng" : id === "a2" ? "art" : null),
  getDepartmentLabel: (id: string) => (id === "eng" ? "Engineering" : id === "art" ? "Art" : id),
};

describe("buildSwimlanes", () => {
  it("returns one implicit lane when grouping is off, preserving order", () => {
    const cards = [card({ id: "c1" }), card({ id: "c2" })];

    const lanes = buildSwimlanes(cards, "none", context);

    expect(lanes).toHaveLength(1);
    expect(lanes[0].key).toBe("all");
    expect(lanes[0].cards.map((c) => c.id)).toEqual(["c1", "c2"]);
  });

  it("groups by assignee and sorts lanes by label", () => {
    const cards = [
      card({ id: "c1", assignee_agent_id: "zeta" }),
      card({ id: "c2", assignee_agent_id: "alpha" }),
      card({ id: "c3", assignee_agent_id: "zeta" }),
    ];

    const lanes = buildSwimlanes(cards, "assignee", context);

    expect(lanes.map((l) => l.labelEn)).toEqual(["Agent ALPHA", "Agent ZETA"]);
    expect(lanes[1].cards.map((c) => c.id)).toEqual(["c1", "c3"]);
  });

  it("puts the catch-all lane last even though its label would sort earlier", () => {
    const cards = [
      card({ id: "c1", assignee_agent_id: null }),
      card({ id: "c2", assignee_agent_id: "zeta" }),
    ];

    const lanes = buildSwimlanes(cards, "assignee", context);

    expect(lanes.map((l) => l.labelEn)).toEqual(["Agent ZETA", "Unassigned"]);
  });

  it("groups by department via the assignee's department", () => {
    const cards = [
      card({ id: "c1", assignee_agent_id: "a1" }),
      card({ id: "c2", assignee_agent_id: "a2" }),
      card({ id: "c3", assignee_agent_id: "a1" }),
      card({ id: "c4", assignee_agent_id: "unknown" }),
    ];

    const lanes = buildSwimlanes(cards, "department", context);

    expect(lanes.map((l) => l.labelEn)).toEqual(["Art", "Engineering", "No department"]);
    expect(lanes.find((l) => l.labelEn === "Engineering")?.cards.map((c) => c.id)).toEqual(["c1", "c3"]);
  });

  it("groups by topic and treats blank topics as uncategorised", () => {
    const cards = [
      card({ id: "c1", topic: "combat" }),
      card({ id: "c2", topic: "   " }),
      card({ id: "c3", topic: null }),
      card({ id: "c4", topic: "Audio" }),
    ];

    const lanes = buildSwimlanes(cards, "topic", context);

    expect(lanes.map((l) => l.labelEn)).toEqual(["Audio", "combat", "No topic"]);
    expect(lanes.find((l) => l.labelEn === "No topic")?.cards.map((c) => c.id)).toEqual(["c2", "c3"]);
  });

  it("keeps every card exactly once across lanes", () => {
    const cards = [
      card({ id: "c1", topic: "a" }),
      card({ id: "c2", topic: "b" }),
      card({ id: "c3" }),
    ];

    const lanes = buildSwimlanes(cards, "topic", context);

    expect(lanes.flatMap((l) => l.cards.map((c) => c.id)).sort()).toEqual(["c1", "c2", "c3"]);
  });
});

describe("collectTopics", () => {
  it("returns distinct trimmed topics sorted case-insensitively", () => {
    const cards = [
      card({ id: "c1", topic: "combat" }),
      card({ id: "c2", topic: "Audio" }),
      card({ id: "c3", topic: "combat" }),
      card({ id: "c4", topic: "  " }),
      card({ id: "c5", topic: null }),
    ];

    expect(collectTopics(cards)).toEqual(["Audio", "combat"]);
  });
});

describe("isSwimlaneAxis", () => {
  it("accepts known axes and rejects anything else", () => {
    expect(isSwimlaneAxis("topic")).toBe(true);
    expect(isSwimlaneAxis("none")).toBe(true);
    expect(isSwimlaneAxis("epic")).toBe(false);
    expect(isSwimlaneAxis(null)).toBe(false);
  });
});
