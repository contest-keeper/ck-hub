-- A contest of the organization (e.g. RCPC): the profile its sticks start from and the judge rounds
-- it follows. A stick belongs to a contest when its `contest` text is the contest's name, which is
-- what Keeper Forge and enrolment already write, so nothing about sticks changes.
CREATE TABLE contests (
    organization_id    text  NOT NULL REFERENCES organizations (id),
    name               text  NOT NULL,
    default_profile_id text,
    rounds             jsonb NOT NULL DEFAULT '[]',
    PRIMARY KEY (organization_id, name)
);

ALTER TABLE contests ENABLE ROW LEVEL SECURITY;
ALTER TABLE contests FORCE ROW LEVEL SECURITY;
CREATE POLICY in_organization ON contests
    USING (organization_id = current_setting('ck.org_id', true))
    WITH CHECK (organization_id = current_setting('ck.org_id', true));
