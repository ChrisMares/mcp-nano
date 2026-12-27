CREATE INDEX IF NOT EXISTS idx_job_status_status_created_at
    ON job_status (status, created_at);

CREATE INDEX IF NOT EXISTS idx_file_metadata_repo_name
    ON file_metadata (repo_name);

CREATE INDEX IF NOT EXISTS idx_file_metadata_group_id
    ON file_metadata (group_id);

CREATE INDEX IF NOT EXISTS idx_file_metadata_collection
    ON file_metadata (collection);
