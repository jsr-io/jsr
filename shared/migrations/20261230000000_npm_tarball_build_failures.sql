CREATE TABLE npm_tarball_build_failures (
  scope text NOT NULL,
  name text NOT NULL,
  version text NOT NULL,
  revision integer NOT NULL,
  attempts integer NOT NULL DEFAULT 1,
  created_at timestamp with time zone NOT NULL DEFAULT now(),
  updated_at timestamp with time zone NOT NULL DEFAULT now(),
  PRIMARY KEY (scope, name, version, revision),
  FOREIGN KEY (scope, name, version) REFERENCES package_versions (scope, name, version) ON DELETE CASCADE
);
SELECT manage_updated_at('npm_tarball_build_failures');
