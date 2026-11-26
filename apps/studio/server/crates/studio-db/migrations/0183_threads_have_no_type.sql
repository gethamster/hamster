-- A thread is a thread: threads no longer have a type (goal, initiative or work) or parent
-- threads. Every thread Studio creates was 'work'; goal and initiative threads had no
-- remaining way to be created or grouped, and nothing reads the type or the parent links.
-- Existing threads stay readable: only the type column and the parent links go.
-- squawk-ignore ban-drop-table
DROP TABLE workspace_thread_parents;
-- squawk-ignore ban-drop-column
ALTER TABLE workspace_threads DROP COLUMN thread_kind;
