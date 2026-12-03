-- Synthetic Cursor IDE workspace store (`User/workspaceStorage/<id>/state.vscdb`).
CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);
INSERT INTO ItemTable VALUES (
    'composer.composerData',
    '{"allComposers":[{"composerId":"synthetic-ide-composer"}],"selectedComposerIds":["synthetic-ide-composer"]}'
);
INSERT INTO ItemTable VALUES ('unrelated.workspace.state', 'do not capture');
