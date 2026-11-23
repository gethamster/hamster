-- Admin review of the bot's ambient engagement decisions (features/slack-and-teams-team-bots.md,
-- "Feedback loop and evals"). One current label per decision, so relabelling replaces it; the
-- team reads precision at the thresholds from these rows.
--
-- helpful / not_helpful judge a note the bot posted. should_have_posted / correct_silence judge
-- a decision that stayed silent. The server checks that a label fits the decision (posted or not).
CREATE TABLE chat_decision_labels (
    decision_id uuid PRIMARY KEY REFERENCES chat_decisions(id) ON DELETE CASCADE,
    label text NOT NULL CHECK (label IN ('helpful', 'not_helpful', 'should_have_posted', 'correct_silence')),
    note text CHECK (char_length(note) <= 1000),
    labelled_by uuid REFERENCES users(id) ON DELETE SET NULL,
    labelled_at timestamptz NOT NULL DEFAULT now()
);
