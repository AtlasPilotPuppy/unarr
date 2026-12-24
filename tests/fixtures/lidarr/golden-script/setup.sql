-- golden-script: two tags on Franz Ferdinand, for a list of them.
INSERT INTO Tags (Id, Label) VALUES (1, 'ita'), (2, 'usenet-only');
UPDATE Artists SET Tags = '[1, 2]' WHERE Id = 27;
-- An album without a date and without a line of overview.
UPDATE Albums SET ReleaseDate = NULL WHERE Id = 1344;
