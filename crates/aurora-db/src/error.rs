use sqlx::error::ErrorKind;

/// Database error with constraint violations classified.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("unique violation on {constraint:?}")]
    UniqueViolation { constraint: Option<String> },
    #[error("foreign key violation on {constraint:?}")]
    ForeignKeyViolation { constraint: Option<String> },
    #[error("check violation on {constraint:?}")]
    CheckViolation { constraint: Option<String> },
    #[error("not found")]
    NotFound,
    #[error("migration failed: {0}")]
    Migrate(#[source] sqlx::migrate::MigrateError),
    #[error("database error: {0}")]
    Other(#[source] sqlx::Error),
}

impl DbError {
    /// Constraint name for violation variants.
    pub fn constraint(&self) -> Option<&str> {
        match self {
            Self::UniqueViolation { constraint }
            | Self::ForeignKeyViolation { constraint }
            | Self::CheckViolation { constraint } => constraint.as_deref(),
            _ => None,
        }
    }

    /// The database refused the data itself, so sending the same rows again fails the same
    /// way: SQLSTATE class 23 (integrity constraint violation) or 22 (data exception). A
    /// connection, pool, permission, schema or server error is not one.
    pub fn refused_data(&self) -> bool {
        match self {
            Self::UniqueViolation { .. }
            | Self::ForeignKeyViolation { .. }
            | Self::CheckViolation { .. } => true,
            Self::Other(sqlx::Error::Database(db)) => db
                .code()
                .is_some_and(|c| c.starts_with("22") || c.starts_with("23")),
            _ => false,
        }
    }

    /// A value the database cannot hold: SQLSTATE class 22 (data exception). Narrower than
    /// [`refused_data`](Self::refused_data): a constraint violation is not one.
    pub fn data_exception(&self) -> bool {
        matches!(self, Self::Other(sqlx::Error::Database(db))
            if db.code().is_some_and(|c| c.starts_with("22")))
    }

    /// The SQLSTATE or violation kind and the constraint's name: safe to log, unlike the
    /// server's message, which can quote a value.
    pub fn refusal_kind(&self) -> String {
        let kind = match self {
            Self::UniqueViolation { .. } => "unique violation".to_owned(),
            Self::ForeignKeyViolation { .. } => "foreign key violation".to_owned(),
            Self::CheckViolation { .. } => "check violation".to_owned(),
            Self::Other(sqlx::Error::Database(db)) => {
                format!("SQLSTATE {}", db.code().unwrap_or_default())
            }
            _ => "other".to_owned(),
        };
        match self.constraint() {
            Some(c) => format!("{kind} ({c})"),
            None => kind,
        }
    }
}

impl From<sqlx::Error> for DbError {
    fn from(e: sqlx::Error) -> Self {
        if matches!(e, sqlx::Error::RowNotFound) {
            return Self::NotFound;
        }
        if let Some(db) = e.as_database_error() {
            let constraint = db.constraint().map(str::to_owned);
            match db.kind() {
                ErrorKind::UniqueViolation => return Self::UniqueViolation { constraint },
                ErrorKind::ForeignKeyViolation => return Self::ForeignKeyViolation { constraint },
                ErrorKind::CheckViolation => return Self::CheckViolation { constraint },
                _ => {}
            }
        }
        Self::Other(e)
    }
}
