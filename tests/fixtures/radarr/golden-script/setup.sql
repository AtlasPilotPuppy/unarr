-- golden-script: two tags on Candyman, for a list of them.
UPDATE Movies SET Tags = '[1, 3]' WHERE Id = 20;
-- One of them allows Usenet alone.
UPDATE DelayProfiles SET EnableTorrent = 1;
-- Backcountry with nothing where a value can be missing.
UPDATE MovieMetadata SET Overview = NULL, InCinemas = NULL, PhysicalRelease = NULL, ImdbId = NULL, Genres = '[]'
    WHERE Id = (SELECT MovieMetadataId FROM Movies WHERE Id = 10);
-- Movies whose original language is Unknown, Flemish and Brazilian
-- Portuguese, for their deletion.
UPDATE MovieMetadata SET OriginalLanguage = 0 WHERE Id = (SELECT MovieMetadataId FROM Movies WHERE Id = 14);
UPDATE MovieMetadata SET OriginalLanguage = 19 WHERE Id = (SELECT MovieMetadataId FROM Movies WHERE Id = 15);
UPDATE MovieMetadata SET OriginalLanguage = 30 WHERE Id = (SELECT MovieMetadataId FROM Movies WHERE Id = 16);
-- No release refused for its custom formats.
UPDATE QualityProfiles SET MinFormatScore = -100000;
