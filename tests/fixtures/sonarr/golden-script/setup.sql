-- golden-script: two tags on The Pitt, for a list of them.
UPDATE Series SET Tags = '[1, 2]' WHERE Id = 1;
-- A series whose original language is unknown, for its deletion.
UPDATE Series SET OriginalLanguage = 0 WHERE Id = 8;
-- No release refused for its custom formats.
UPDATE QualityProfiles SET MinFormatScore = -100000;
-- The first two episodes of Daredevil: Born Again wanted.
UPDATE Episodes SET Monitored = 1 WHERE SeriesId = 2 AND SeasonNumber = 1 AND EpisodeNumber IN (1, 2);
