-- Validate 0006's browser-session login-kind constraint in its own transaction.
ALTER TABLE browser_sessions VALIDATE CONSTRAINT browser_sessions_login_kind_check;
