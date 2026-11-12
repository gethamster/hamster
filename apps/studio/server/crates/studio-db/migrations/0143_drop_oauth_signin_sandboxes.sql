-- Provider sign-in no longer places sandboxes: Studio makes the sign-in requests
-- itself. Drop the record table 0141 added; nothing reads or writes it.
-- squawk-ignore ban-drop-table
DROP TABLE IF EXISTS oauth_signin_sandboxes;
