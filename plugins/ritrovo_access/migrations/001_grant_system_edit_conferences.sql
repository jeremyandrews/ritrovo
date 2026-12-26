-- The kernel's `system` role may edit conferences.
--
-- Work with nobody signed in, the demo seed and any plugin's cron or queue
-- worker, acts as the kernel's `system` account. This plugin answers for every
-- edit of a conference and asks for `edit conferences`, which the kernel, not
-- knowing it, does not give that role. The role is not part of a configuration
-- set, so the grant is made here, where the permission is declared.
--
-- Runs once per site (plugin_migration), so a revoked grant stays revoked.

INSERT INTO role_permissions (role_id, permission)
SELECT id, 'edit conferences' FROM roles
WHERE (tenant_id IS NULL AND name = 'system')
   OR (tenant_id IS NOT NULL AND local_name = 'system')
ON CONFLICT (role_id, permission) DO NOTHING;
