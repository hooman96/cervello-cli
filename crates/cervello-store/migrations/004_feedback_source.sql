-- Who gave a verdict, so evaluation can tell an agent's dismissals from a
-- person's: human-cli | mcp-agent | hook. Older rows came from the CLI.
ALTER TABLE feedback ADD COLUMN source TEXT NOT NULL DEFAULT 'human-cli';
