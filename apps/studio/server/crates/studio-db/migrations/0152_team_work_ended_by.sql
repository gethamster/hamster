-- Why a thread's work ended for good, as `team_work::end_in_tx` records it: `stopped` by a
-- member or `change_merged`, the code it also gives the deliveries it withdraws. A delivery a
-- dispatch held through that end is withdrawn later with the same code. Work that ended
-- before this column reads as a member's stop.
ALTER TABLE team_work ADD COLUMN ended_by text;
