-- A removed storage connection is kept (retired) so the history of its
-- jobs keeps its link, but its name and location are freed so the same
-- storage can be added again (both are UNIQUE). As for removed schedules.
UPDATE destinations
   SET name = name || ' (removed ' || id || ')',
       location = location || ' (removed ' || id || ')'
 WHERE class = 'online'
   AND state = 'retired'
   AND name IS NOT NULL
   AND name NOT LIKE '% (removed ' || id || ')';
