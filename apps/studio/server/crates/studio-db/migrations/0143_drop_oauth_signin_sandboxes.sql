-- Provider sign-in no longer places sandboxes: Studio makes the sign-in requests
-- itself. Drop the record table 0141 added.
DROP TABLE IF EXISTS oauth_signin_sandboxes;
