-- A project opts in to a preview link: its delivery agent starts the app it changed and declares a thread preview.
ALTER TABLE projects ADD COLUMN preview_links boolean NOT NULL DEFAULT false;
