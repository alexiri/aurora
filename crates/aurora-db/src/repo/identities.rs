//! External (OIDC) identities linked to users.

use super::users::UserRow;
use crate::DbError;
use sqlx::PgExecutor;
use uuid::Uuid;

const COLS: &str = "id, email::text AS email, email_verified_at, display_name, \
    display_name_edited_at, is_instance_admin, disabled_at, default_org_id, last_login_at, created_at, updated_at";

/// The user linked to `(provider, subject)`, if any.
pub async fn find_user<'e, E: PgExecutor<'e>>(
    exec: E,
    provider: &str,
    subject: &str,
) -> Result<Option<UserRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM users WHERE id =
           (SELECT user_id FROM user_identities WHERE provider_id = $1 AND subject = $2)"
    )))
    .bind(provider)
    .bind(subject)
    .fetch_optional(exec)
    .await?)
}

/// The provider ids and subjects linked to a user, lowest `provider_id` first (the preview's
/// deterministic choice when a user has several identities, D-162).
pub async fn by_user<'e, E: PgExecutor<'e>>(
    exec: E,
    user: Uuid,
) -> Result<Vec<(String, String)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT provider_id, subject FROM user_identities WHERE user_id = $1 \
         ORDER BY provider_id ASC, subject ASC",
    )
    .bind(user)
    .fetch_all(exec)
    .await?)
}

/// How many identities are linked per provider id, for the given ids (the settings preview's
/// `identities_orphaned`, SET-4). Ids without an identity are absent.
pub async fn counts_by_provider<'e, E: PgExecutor<'e>>(
    exec: E,
    provider_ids: &[String],
) -> Result<Vec<(String, i64)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT provider_id, count(*)::bigint FROM user_identities \
         WHERE provider_id = ANY($1) GROUP BY provider_id ORDER BY provider_id",
    )
    .bind(provider_ids)
    .fetch_all(exec)
    .await?)
}

/// Link `(provider, subject)` to `user`. A duplicate is `DbError::UniqueViolation`
/// on `user_identities_provider_id_subject_key`.
pub async fn insert<'e, E: PgExecutor<'e>>(
    exec: E,
    user: Uuid,
    provider: &str,
    subject: &str,
    email: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO user_identities (id, user_id, provider_id, subject, email_at_link)
         VALUES ($1, $2, $3, $4, $5::citext)",
    )
    .bind(Uuid::now_v7())
    .bind(user)
    .bind(provider)
    .bind(subject)
    .bind(email)
    .execute(exec)
    .await?;
    Ok(())
}

/// (P6-PINGS, C-1183) The SSO username of an identity as of its latest sign-in (null: none).
pub async fn set_username<'e, E: PgExecutor<'e>>(
    exec: E,
    provider: &str,
    subject: &str,
    username: Option<&str>,
) -> Result<(), DbError> {
    sqlx::query("UPDATE user_identities SET username = $3 WHERE provider_id = $1 AND subject = $2")
        .bind(provider)
        .bind(subject)
        .bind(username)
        .execute(exec)
        .await?;
    Ok(())
}

/// (C-1183) The **active** members of `org` whose identity at `provider` has this username,
/// compared case-insensitively (ASCII case only: no trimming and no Unicode folding). At most
/// two rows: the caller links only on exactly one.
pub async fn active_members_by_username<'e, E: PgExecutor<'e>>(
    exec: E,
    provider: &str,
    org: Uuid,
    username: &str,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT u.id FROM user_identities i
           JOIN users u ON u.id = i.user_id AND u.disabled_at IS NULL
           JOIN org_members m ON m.user_id = u.id AND m.org_id = $2 AND m.status = 'active'
          WHERE i.provider_id = $1
            AND translate(i.username, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz')
              = translate($3, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz')
            AND lower(i.username) = lower($3)
          LIMIT 2",
    )
    .bind(provider)
    .bind(org)
    .bind(username)
    .fetch_all(exec)
    .await?)
}

/// (C-1183) Whether any active member of `org` has a username from `provider`.
pub async fn any_member_username<'e, E: PgExecutor<'e>>(
    exec: E,
    provider: &str,
    org: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_identities i
           JOIN org_members m ON m.user_id = i.user_id AND m.org_id = $2 AND m.status = 'active'
          WHERE i.provider_id = $1 AND i.username IS NOT NULL)",
    )
    .bind(provider)
    .bind(org)
    .fetch_one(exec)
    .await?)
}

pub struct NewSsoUser<'a> {
    pub id: Uuid,
    /// Already trimmed and lower-cased.
    pub email: &'a str,
    pub display_name: &'a str,
    pub email_verified: bool,
    pub is_instance_admin: bool,
}

/// Insert a user without a password (SSO only).
pub async fn insert_user<'e, E: PgExecutor<'e>>(
    exec: E,
    u: &NewSsoUser<'_>,
) -> Result<UserRow, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO users (id, email, display_name, email_verified_at, is_instance_admin)
         VALUES ($1, $2::citext, $3, CASE WHEN $4 THEN now() END, $5)
         RETURNING {COLS}"
    )))
    .bind(u.id)
    .bind(u.email)
    .bind(u.display_name)
    .bind(u.email_verified)
    .bind(u.is_instance_admin)
    .fetch_one(exec)
    .await?)
}
