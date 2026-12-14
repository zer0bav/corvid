-- Triage fields for findings: severity (info|low|medium|high|critical) and status.
ALTER TABLE findings ADD COLUMN severity TEXT;
ALTER TABLE findings ADD COLUMN status TEXT NOT NULL DEFAULT 'open';
