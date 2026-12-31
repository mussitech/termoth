use rusqlite::{OptionalExtension, Row, Transaction, TransactionBehavior, params};

use crate::{
    CommandBlock, NewCommandBlock, NewNotification, Notification, NotificationSeverity, Pane,
    PaneStatus, Project, Store, StoreError, Workspace,
};

impl Store {
    /// Inserts or updates a project in place without triggering cascade deletes.
    pub fn upsert_project(&self, project: &Project) -> Result<(), StoreError> {
        require_non_empty(&project.id, "project id must not be empty")?;
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO projects (
                 id, name, root_path, default_shell, sort_order, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 name = excluded.name,
                 root_path = excluded.root_path,
                 default_shell = excluded.default_shell,
                 sort_order = excluded.sort_order,
                 updated_at_ms = excluded.updated_at_ms",
        )?;
        stmt.execute(params![
            project.id,
            project.name,
            project.root_path,
            project.default_shell,
            project.sort_order,
            project.created_at_ms,
            project.updated_at_ms,
        ])?;
        Ok(())
    }

    /// Fetches a project by ID.
    pub fn get_project(&self, id: &str) -> Result<Option<Project>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name, root_path, default_shell, sort_order, created_at_ms, updated_at_ms
             FROM projects
             WHERE id = ?1",
        )?;
        let project = stmt.query_row(params![id], decode_project).optional()?;
        Ok(project)
    }

    /// Lists all projects ordered by `sort_order`, `created_at_ms`, and `id`.
    pub fn list_projects(&self) -> Result<Vec<Project>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name, root_path, default_shell, sort_order, created_at_ms, updated_at_ms
             FROM projects
             ORDER BY sort_order ASC, created_at_ms ASC, id ASC",
        )?;
        let rows = stmt.query_map([], decode_project)?;
        let mut projects = Vec::new();
        for row in rows {
            projects.push(row?);
        }
        Ok(projects)
    }

    /// Deletes a project by ID, cascading to its workspaces, panes, and command blocks.
    pub fn delete_project(&self, id: &str) -> Result<bool, StoreError> {
        let mut stmt = self
            .conn
            .prepare_cached("DELETE FROM projects WHERE id = ?1")?;
        let deleted = stmt.execute(params![id])?;
        Ok(deleted > 0)
    }

    /// Inserts or updates a workspace in place without triggering cascade deletes.
    pub fn upsert_workspace(&self, workspace: &Workspace) -> Result<(), StoreError> {
        require_non_empty(&workspace.id, "workspace id must not be empty")?;
        require_non_empty(
            &workspace.project_id,
            "workspace project_id must not be empty",
        )?;
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO workspaces (
                 id, project_id, name, layout_json, active_pane_id, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 project_id = excluded.project_id,
                 name = excluded.name,
                 layout_json = excluded.layout_json,
                 active_pane_id = excluded.active_pane_id,
                 updated_at_ms = excluded.updated_at_ms",
        )?;
        stmt.execute(params![
            workspace.id,
            workspace.project_id,
            workspace.name,
            workspace.layout_json,
            workspace.active_pane_id,
            workspace.created_at_ms,
            workspace.updated_at_ms,
        ])?;
        Ok(())
    }

    /// Fetches a workspace by ID.
    pub fn get_workspace(&self, id: &str) -> Result<Option<Workspace>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, project_id, name, layout_json, active_pane_id, created_at_ms, updated_at_ms
             FROM workspaces
             WHERE id = ?1",
        )?;
        let workspace = stmt.query_row(params![id], decode_workspace).optional()?;
        Ok(workspace)
    }

    /// Lists all workspaces belonging to a project.
    pub fn list_workspaces(&self, project_id: &str) -> Result<Vec<Workspace>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, project_id, name, layout_json, active_pane_id, created_at_ms, updated_at_ms
             FROM workspaces
             WHERE project_id = ?1
             ORDER BY created_at_ms ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![project_id], decode_workspace)?;
        let mut workspaces = Vec::new();
        for row in rows {
            workspaces.push(row?);
        }
        Ok(workspaces)
    }

    /// Updates a workspace's active pane pointer.
    pub fn set_workspace_active_pane(
        &self,
        workspace_id: &str,
        active_pane_id: Option<&str>,
        updated_at_ms: i64,
    ) -> Result<bool, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "UPDATE workspaces
             SET active_pane_id = ?2, updated_at_ms = ?3
             WHERE id = ?1",
        )?;
        let updated = stmt.execute(params![workspace_id, active_pane_id, updated_at_ms])?;
        Ok(updated > 0)
    }

    /// Deletes a workspace by ID, cascading to its panes and command blocks.
    pub fn delete_workspace(&self, id: &str) -> Result<bool, StoreError> {
        let mut stmt = self
            .conn
            .prepare_cached("DELETE FROM workspaces WHERE id = ?1")?;
        let deleted = stmt.execute(params![id])?;
        Ok(deleted > 0)
    }

    /// Inserts or updates a pane in place without triggering cascade deletes.
    ///
    /// Unconditionally passes `title` and `cwd` through `termoth-redact` before
    /// writing to SQLite. If an existing pane moves to a different workspace,
    /// any stale `active_pane_id` pointer on another workspace is cleared
    /// atomically within the same transaction.
    pub fn upsert_pane(&self, pane: &Pane) -> Result<(), StoreError> {
        require_non_empty(&pane.id, "pane id must not be empty")?;
        require_non_empty(&pane.workspace_id, "pane workspace_id must not be empty")?;
        let title_redacted = self.redactor.redact(&pane.title);
        let cwd_redacted = self.redactor.redact(&pane.cwd);

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO panes (
                     id, workspace_id, title, cwd, shell, status, exit_code,
                     created_at_ms, updated_at_ms, closed_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                     workspace_id = excluded.workspace_id,
                     title = excluded.title,
                     cwd = excluded.cwd,
                     shell = excluded.shell,
                     status = excluded.status,
                     exit_code = excluded.exit_code,
                     updated_at_ms = excluded.updated_at_ms,
                     closed_at_ms = excluded.closed_at_ms",
            )?;
            stmt.execute(params![
                pane.id,
                pane.workspace_id,
                title_redacted.as_ref(),
                cwd_redacted.as_ref(),
                pane.shell,
                pane.status.as_str(),
                pane.exit_code,
                pane.created_at_ms,
                pane.updated_at_ms,
                pane.closed_at_ms,
            ])?;
        }
        {
            let mut clear_stmt = tx.prepare_cached(
                "UPDATE workspaces
                 SET active_pane_id = NULL
                 WHERE active_pane_id = ?1 AND id != ?2",
            )?;
            clear_stmt.execute(params![pane.id, pane.workspace_id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Fetches a pane by ID.
    pub fn get_pane(&self, id: &str) -> Result<Option<Pane>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, workspace_id, title, cwd, shell, status, exit_code,
                    created_at_ms, updated_at_ms, closed_at_ms
             FROM panes
             WHERE id = ?1",
        )?;
        let raw = stmt.query_row(params![id], decode_raw_pane).optional()?;
        raw.map(RawPane::into_pane).transpose()
    }

    /// Lists all panes belonging to a workspace.
    pub fn list_panes(&self, workspace_id: &str) -> Result<Vec<Pane>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, workspace_id, title, cwd, shell, status, exit_code,
                    created_at_ms, updated_at_ms, closed_at_ms
             FROM panes
             WHERE workspace_id = ?1
             ORDER BY created_at_ms ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![workspace_id], decode_raw_pane)?;
        let mut panes = Vec::new();
        for row in rows {
            panes.push(row?.into_pane()?);
        }
        Ok(panes)
    }

    /// Updates a pane's lifecycle status, exit code, and optional closed timestamp.
    pub fn update_pane_status(
        &self,
        pane_id: &str,
        status: PaneStatus,
        exit_code: Option<i32>,
        updated_at_ms: i64,
        closed_at_ms: Option<i64>,
    ) -> Result<bool, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "UPDATE panes
             SET status = ?2, exit_code = ?3, updated_at_ms = ?4, closed_at_ms = ?5
             WHERE id = ?1",
        )?;
        let updated = stmt.execute(params![
            pane_id,
            status.as_str(),
            exit_code,
            updated_at_ms,
            closed_at_ms,
        ])?;
        Ok(updated > 0)
    }

    /// Deletes a pane by ID, clearing any workspace `active_pane_id` pointer
    /// and cascading to its command blocks within a transaction.
    pub fn delete_pane(&self, id: &str) -> Result<bool, StoreError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        {
            let mut clear_stmt = tx.prepare_cached(
                "UPDATE workspaces
                 SET active_pane_id = NULL
                 WHERE active_pane_id = ?1",
            )?;
            clear_stmt.execute(params![id])?;
        }
        let deleted = {
            let mut delete_stmt = tx.prepare_cached("DELETE FROM panes WHERE id = ?1")?;
            delete_stmt.execute(params![id])?
        };
        tx.commit()?;
        Ok(deleted > 0)
    }

    /// Records a command block metadata entry after unconditionally redacting `command` and `cwd`.
    pub fn insert_command_block(
        &self,
        block: &NewCommandBlock,
    ) -> Result<CommandBlock, StoreError> {
        require_non_empty(&block.pane_id, "command block pane_id must not be empty")?;
        let command_redacted = self.redactor.redact(&block.command).into_owned();
        let cwd_redacted = self.redactor.redact(&block.cwd).into_owned();
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO command_blocks (
                 pane_id, command_redacted, cwd, exit_code, started_at_ms, finished_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        stmt.execute(params![
            block.pane_id,
            command_redacted,
            cwd_redacted,
            block.exit_code,
            block.started_at_ms,
            block.finished_at_ms,
        ])?;
        let id = self.conn.last_insert_rowid();
        Ok(CommandBlock {
            id,
            pane_id: block.pane_id.clone(),
            command_redacted,
            cwd: cwd_redacted,
            exit_code: block.exit_code,
            started_at_ms: block.started_at_ms,
            finished_at_ms: block.finished_at_ms,
        })
    }

    /// Records completion metadata (`exit_code`, `finished_at_ms`) for a command block.
    pub fn finish_command_block(
        &self,
        id: i64,
        exit_code: Option<i32>,
        finished_at_ms: i64,
    ) -> Result<bool, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "UPDATE command_blocks
             SET exit_code = ?2, finished_at_ms = ?3
             WHERE id = ?1",
        )?;
        let updated = stmt.execute(params![id, exit_code, finished_at_ms])?;
        Ok(updated > 0)
    }

    /// Lists the most recent command blocks for a pane, newest first.
    pub fn list_command_blocks(
        &self,
        pane_id: &str,
        limit: usize,
    ) -> Result<Vec<CommandBlock>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, pane_id, command_redacted, cwd, exit_code, started_at_ms, finished_at_ms
             FROM command_blocks
             WHERE pane_id = ?1
             ORDER BY started_at_ms DESC, id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![pane_id, clamp_limit(limit)], decode_command_block)?;
        let mut blocks = Vec::new();
        for row in rows {
            blocks.push(row?);
        }
        Ok(blocks)
    }

    /// Retains at most `max_per_pane` newest command blocks per pane, deleting older rows.
    pub fn prune_command_blocks(&self, max_per_pane: usize) -> Result<usize, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "DELETE FROM command_blocks
             WHERE id IN (
                 SELECT id FROM (
                     SELECT id,
                            ROW_NUMBER() OVER (
                                PARTITION BY pane_id
                                ORDER BY started_at_ms DESC, id DESC
                            ) AS rn
                     FROM command_blocks
                 )
                 WHERE rn > ?1
             )",
        )?;
        let deleted = stmt.execute(params![clamp_limit(max_per_pane)])?;
        Ok(deleted)
    }

    /// Records a notification after unconditionally redacting `source`, `title`, and `body`.
    pub fn insert_notification(
        &self,
        notification: &NewNotification,
    ) -> Result<Notification, StoreError> {
        require_non_empty(
            &notification.source,
            "notification source must not be empty",
        )?;
        let source_redacted = self.redactor.redact(&notification.source).into_owned();
        let title_redacted = self.redactor.redact(&notification.title).into_owned();
        let body_redacted = self.redactor.redact(&notification.body).into_owned();
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO notifications (
                 pane_id, source, severity, title_redacted, body_redacted,
                 created_at_ms, read_at_ms, resolved_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL)",
        )?;
        stmt.execute(params![
            notification.pane_id,
            source_redacted,
            notification.severity.as_str(),
            title_redacted,
            body_redacted,
            notification.created_at_ms,
        ])?;
        let id = self.conn.last_insert_rowid();
        Ok(Notification {
            id,
            pane_id: notification.pane_id.clone(),
            source: source_redacted,
            severity: notification.severity,
            title_redacted,
            body_redacted,
            created_at_ms: notification.created_at_ms,
            read_at_ms: None,
            resolved_at_ms: None,
        })
    }

    /// Lists the most recent notifications, newest first.
    pub fn list_notifications(&self, limit: usize) -> Result<Vec<Notification>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, pane_id, source, severity, title_redacted, body_redacted,
                    created_at_ms, read_at_ms, resolved_at_ms
             FROM notifications
             ORDER BY created_at_ms DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![clamp_limit(limit)], decode_raw_notification)?;
        let mut notifications = Vec::new();
        for row in rows {
            notifications.push(row?.into_notification()?);
        }
        Ok(notifications)
    }

    /// Lists the most recent unread notifications, newest first.
    pub fn list_unread_notifications(&self, limit: usize) -> Result<Vec<Notification>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, pane_id, source, severity, title_redacted, body_redacted,
                    created_at_ms, read_at_ms, resolved_at_ms
             FROM notifications
             WHERE read_at_ms IS NULL
             ORDER BY created_at_ms DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![clamp_limit(limit)], decode_raw_notification)?;
        let mut notifications = Vec::new();
        for row in rows {
            notifications.push(row?.into_notification()?);
        }
        Ok(notifications)
    }

    /// Marks a notification as read at `read_at_ms`, preserving any existing read timestamp.
    pub fn mark_notification_read(&self, id: i64, read_at_ms: i64) -> Result<bool, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "UPDATE notifications
             SET read_at_ms = COALESCE(read_at_ms, ?2)
             WHERE id = ?1",
        )?;
        let updated = stmt.execute(params![id, read_at_ms])?;
        Ok(updated > 0)
    }

    /// Marks a notification as resolved at `resolved_at_ms`, preserving any existing resolved timestamp.
    pub fn mark_notification_resolved(
        &self,
        id: i64,
        resolved_at_ms: i64,
    ) -> Result<bool, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "UPDATE notifications
             SET resolved_at_ms = COALESCE(resolved_at_ms, ?2)
             WHERE id = ?1",
        )?;
        let updated = stmt.execute(params![id, resolved_at_ms])?;
        Ok(updated > 0)
    }

    /// Retains at most `max_rows` newest notifications overall, deleting older rows.
    pub fn prune_notifications(&self, max_rows: usize) -> Result<usize, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "DELETE FROM notifications
             WHERE id IN (
                 SELECT id FROM (
                     SELECT id,
                            ROW_NUMBER() OVER (
                                ORDER BY created_at_ms DESC, id DESC
                            ) AS rn
                     FROM notifications
                 )
                 WHERE rn > ?1
             )",
        )?;
        let deleted = stmt.execute(params![clamp_limit(max_rows)])?;
        Ok(deleted)
    }
}

pub(crate) fn require_non_empty(value: &str, message: &'static str) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        return Err(StoreError::InvalidArgument(message));
    }
    Ok(())
}

pub(crate) fn clamp_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn decode_project(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        root_path: row.get(2)?,
        default_shell: row.get(3)?,
        sort_order: row.get(4)?,
        created_at_ms: row.get(5)?,
        updated_at_ms: row.get(6)?,
    })
}

fn decode_workspace(row: &Row<'_>) -> rusqlite::Result<Workspace> {
    Ok(Workspace {
        id: row.get(0)?,
        project_id: row.get(1)?,
        name: row.get(2)?,
        layout_json: row.get(3)?,
        active_pane_id: row.get(4)?,
        created_at_ms: row.get(5)?,
        updated_at_ms: row.get(6)?,
    })
}

struct RawPane {
    id: String,
    workspace_id: String,
    title: String,
    cwd: String,
    shell: String,
    status: String,
    exit_code: Option<i32>,
    created_at_ms: i64,
    updated_at_ms: i64,
    closed_at_ms: Option<i64>,
}

impl RawPane {
    fn into_pane(self) -> Result<Pane, StoreError> {
        Ok(Pane {
            id: self.id,
            workspace_id: self.workspace_id,
            title: self.title,
            cwd: self.cwd,
            shell: self.shell,
            status: PaneStatus::from_db_str(&self.status)?,
            exit_code: self.exit_code,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            closed_at_ms: self.closed_at_ms,
        })
    }
}

fn decode_raw_pane(row: &Row<'_>) -> rusqlite::Result<RawPane> {
    Ok(RawPane {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        title: row.get(2)?,
        cwd: row.get(3)?,
        shell: row.get(4)?,
        status: row.get(5)?,
        exit_code: row.get(6)?,
        created_at_ms: row.get(7)?,
        updated_at_ms: row.get(8)?,
        closed_at_ms: row.get(9)?,
    })
}

fn decode_command_block(row: &Row<'_>) -> rusqlite::Result<CommandBlock> {
    Ok(CommandBlock {
        id: row.get(0)?,
        pane_id: row.get(1)?,
        command_redacted: row.get(2)?,
        cwd: row.get(3)?,
        exit_code: row.get(4)?,
        started_at_ms: row.get(5)?,
        finished_at_ms: row.get(6)?,
    })
}

struct RawNotification {
    id: i64,
    pane_id: Option<String>,
    source: String,
    severity: String,
    title_redacted: String,
    body_redacted: String,
    created_at_ms: i64,
    read_at_ms: Option<i64>,
    resolved_at_ms: Option<i64>,
}

impl RawNotification {
    fn into_notification(self) -> Result<Notification, StoreError> {
        Ok(Notification {
            id: self.id,
            pane_id: self.pane_id,
            source: self.source,
            severity: NotificationSeverity::from_db_str(&self.severity)?,
            title_redacted: self.title_redacted,
            body_redacted: self.body_redacted,
            created_at_ms: self.created_at_ms,
            read_at_ms: self.read_at_ms,
            resolved_at_ms: self.resolved_at_ms,
        })
    }
}

fn decode_raw_notification(row: &Row<'_>) -> rusqlite::Result<RawNotification> {
    Ok(RawNotification {
        id: row.get(0)?,
        pane_id: row.get(1)?,
        source: row.get(2)?,
        severity: row.get(3)?,
        title_redacted: row.get(4)?,
        body_redacted: row.get(5)?,
        created_at_ms: row.get(6)?,
        read_at_ms: row.get(7)?,
        resolved_at_ms: row.get(8)?,
    })
}
