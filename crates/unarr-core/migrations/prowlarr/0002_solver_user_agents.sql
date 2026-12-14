-- Not in the original (#155): the FlareSolverr solver's user agent, per
-- host, kept with the cookies its clearance is in, so that a request after
-- a restart goes out with both. A JSON object host -> user agent; NULL in
-- the rows written before.
ALTER TABLE provider_status ADD COLUMN solver_user_agents TEXT;
