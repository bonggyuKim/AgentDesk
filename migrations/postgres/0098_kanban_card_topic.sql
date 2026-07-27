-- Kanban swimlanes need a grouping axis that is not the assignee.
--
-- The board could already filter by assignee and department, but there was no
-- field describing WHAT a card is about, so cards could not be arranged into
-- topic lanes (feature area, epic, milestone). `repo_id` is too coarse — one
-- repo holds every card — and `parent_card_id` models hierarchy, not category.
--
-- Free-text rather than a lookup table: topics are operator-authored labels that
-- churn per project phase, and a FK would force a management UI before the board
-- is even usable. NULL means "no topic" and lands in the uncategorised lane.
ALTER TABLE kanban_cards
    ADD COLUMN IF NOT EXISTS topic TEXT;

-- Swimlane rendering groups by (repo_id, topic); the board always scopes to one
-- repo first, so lead with repo_id.
CREATE INDEX IF NOT EXISTS idx_kanban_cards_repo_topic
    ON kanban_cards (repo_id, topic);
