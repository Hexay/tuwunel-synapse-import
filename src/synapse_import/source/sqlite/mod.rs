//! SQLite, for a Synapse that ran on it: the file opened read-only and
//! immutable, as nothing may change it while Synapse is stopped.
//!
//! rusqlite is blocking, so lookups run on the blocking pool, one at a time on
//! one connection, and each stream reads on its own thread and connection,
//! handing rows over a channel. Every connection sees the same file, so all
//! of them read the same snapshot.

mod sql;
mod typing;

use std::{
	path::{Path, PathBuf},
	sync::{Arc, Mutex},
};

use futures::Stream;
use md5::{Digest, Md5};
use rusqlite::{
	Connection, OpenFlags,
	functions::FunctionFlags,
	types::{ToSqlOutput, Value as SqlValue, ValueRef},
};
use tokio::sync::mpsc;
use tuwunel_core::{Err, Result, err};

use self::{
	sql::{hex, placeholders, uri},
	typing::Columns,
};
use super::{Param, Row, Value};

/// Rows a stream reads ahead of the import.
const STREAM_BUFFER: usize = 1024;

/// `prev_groups` asks with a different number of parameters for each event.
const STATEMENT_CACHE: usize = 64;

const MMAP_BYTES: i64 = 1_073_741_824;

/// Where rows set aside as malformed are reported (`typing`).
type Malformed = Arc<Mutex<Vec<String>>>;

pub(super) struct Sqlite {
	path: PathBuf,
	connection: Arc<Mutex<Connection>>,
	malformed: Malformed,
}

impl Sqlite {
	pub(super) async fn connect(path: &Path) -> Result<Self> {
		let path = path.to_path_buf();
		let opened = path.clone();
		let connection = tokio::task::spawn_blocking(move || open(&opened))
			.await
			.map_err(|e| err!("Cannot open the SQLite database: {e}"))??;

		Ok(Self {
			path,
			connection: Arc::new(Mutex::new(connection)),
			malformed: Malformed::default(),
		})
	}

	/// Another connection to the same immutable file, reporting malformed rows
	/// to this one.
	pub(super) async fn fork(&self) -> Result<Self> {
		let mut fork = Self::connect(&self.path).await?;
		fork.malformed = self.malformed.clone();

		Ok(fork)
	}

	pub(super) async fn rows(&self, sql: &str, params: &[&dyn Param]) -> Result<Vec<Row>> {
		let params = owned_params(params, sql)?;
		let sql = placeholders(sql);
		let connection = self.connection.clone();
		let malformed = self.malformed.clone();

		tokio::task::spawn_blocking(move || {
			let connection = connection
				.lock()
				.map_err(|_| err!("the SQLite connection was poisoned"))?;

			query(&connection, &sql, params, &malformed, |row| {
				Ok::<_, std::convert::Infallible>(Some(row))
			})
		})
		.await
		.map_err(|e| err!("SQLite query failed: {e}"))?
	}

	pub(super) fn stream(
		&self,
		sql: &str,
		params: &[&dyn Param],
	) -> Result<impl Stream<Item = Result<Row>> + Send + use<>> {
		let params = owned_params(params, sql)?;
		let sql = placeholders(sql);
		let path = self.path.clone();
		let malformed = self.malformed.clone();
		let (sender, receiver) = mpsc::channel(STREAM_BUFFER);

		tokio::task::spawn_blocking(move || {
			let sent = open(&path).and_then(|connection| {
				query(&connection, &sql, params, &malformed, |row| {
					// Stops reading once the import drops the stream.
					sender
						.blocking_send(Ok(row))
						.map(|()| None)
						.map_err(drop)
				})
			});

			if let Err(e) = sent {
				sender.blocking_send(Err(e)).ok();
			}
		});

		Ok(futures::stream::unfold(receiver, async |mut receiver| {
			receiver
				.recv()
				.await
				.map(|row| (row, receiver))
		}))
	}

	/// Rows skipped so far because a value didn't fit its column.
	pub(super) fn take_malformed(&self) -> Vec<String> {
		self.malformed
			.lock()
			.map(|mut malformed| std::mem::take(&mut *malformed))
			.unwrap_or_default()
	}

	/// A journal beside the database holds changes the file doesn't have yet,
	/// and a `-shm` file means a connection has it open in WAL mode: Synapse is
	/// still running, or didn't shut down cleanly. Synapse always uses WAL.
	pub(super) fn other_clients(&self) -> Result<Option<String>> {
		let mut found = Vec::new();
		for (suffix, empty_counts) in [("-wal", false), ("-journal", false), ("-shm", true)] {
			let mut file = self.path.clone().into_os_string();
			file.push(suffix);
			let file = PathBuf::from(file);
			match std::fs::metadata(&file) {
				| Ok(metadata) if empty_counts || metadata.len() > 0 =>
					found.push(file.display().to_string()),
				| Ok(_) => {},
				| Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
				| Err(e) => return Err!("Cannot check for {}: {e}", file.display()),
			}
		}

		Ok((!found.is_empty()).then(|| format!("it has {} beside it", found.join(", "))))
	}
}

/// Read-only and immutable: SQLite takes no locks and writes nothing, not even
/// a `-shm` file. `md5` is registered for the verifier's seeded sampling, which
/// PostgreSQL has built in.
fn open(path: &Path) -> Result<Connection> {
	let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
		| OpenFlags::SQLITE_OPEN_URI
		| OpenFlags::SQLITE_OPEN_NO_MUTEX;

	let connection = Connection::open_with_flags(uri(path), flags)
		.map_err(|e| err!("Cannot open the SQLite database {}: {e}", path.display()))?;

	connection.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
	connection
		.create_scalar_function(
			"md5",
			1,
			FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
			|context| {
				Ok(match context.get_raw(0) {
					| ValueRef::Null => None,
					| ValueRef::Text(bytes) | ValueRef::Blob(bytes) => Some(hex(&Md5::digest(bytes))),
					| ValueRef::Integer(n) => Some(hex(&Md5::digest(n.to_string()))),
					| ValueRef::Real(n) => Some(hex(&Md5::digest(n.to_string()))),
				})
			},
		)
		.map_err(|e| err!("Cannot set up the SQLite database: {e}"))?;

	// Fails here, not at the first query, on a file that isn't a database.
	connection
		.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
		.map_err(|e| err!("{} is not a SQLite database: {e}", path.display()))?;

	connection
		.pragma_update(None, "mmap_size", MMAP_BYTES)
		.map_err(|e| err!("Cannot set up the SQLite database: {e}"))?;

	Ok(connection)
}

/// Runs `sql`, handing each row to `each` until it returns an error, which
/// ends the query early; returns the rows `each` kept. A row whose values
/// don't fit their columns goes to `malformed` instead.
fn query<E>(
	connection: &Connection,
	sql: &str,
	params: Vec<SqlValue>,
	malformed: &Malformed,
	mut each: impl FnMut(Row) -> Result<Option<Row>, E>,
) -> Result<Vec<Row>> {
	let failed = |e: rusqlite::Error| err!("SQLite query failed: {e}: {sql}");
	let mut statement = connection.prepare_cached(sql).map_err(failed)?;
	let columns = Columns::of(&statement);
	let mut rows = statement
		.query(rusqlite::params_from_iter(params))
		.map_err(failed)?;

	let mut kept = Vec::new();
	while let Some(row) = rows.next().map_err(failed)? {
		let count = row.as_ref().column_count();
		let mut values = Vec::with_capacity(count);
		for idx in 0..count {
			values.push(value(row.get_ref(idx).map_err(failed)?));
		}

		if let Some(problem) = columns.problem(&values) {
			if let Ok(mut malformed) = malformed.lock() {
				malformed.push(problem);
			}
			continue;
		}

		match each(Row::new(values)) {
			| Ok(Some(row)) => kept.push(row),
			| Ok(None) => {},
			| Err(_) => break,
		}
	}

	Ok(kept)
}

fn value(value: ValueRef<'_>) -> Value {
	match value {
		| ValueRef::Null => Value::Null,
		| ValueRef::Integer(value) => Value::Int(value),
		| ValueRef::Real(value) => Value::Real(value),
		| ValueRef::Text(text) => match std::str::from_utf8(text) {
			| Ok(text) => Value::Text(text.to_owned()),
			| Err(_) => Value::Bytes(text.to_vec()),
		},
		| ValueRef::Blob(bytes) => Value::Bytes(bytes.to_vec()),
	}
}

/// The parameters as values a blocking thread can own.
fn owned_params(params: &[&dyn Param], sql: &str) -> Result<Vec<SqlValue>> {
	params
		.iter()
		.map(|param| match param.sqlite().to_sql() {
			| Ok(ToSqlOutput::Borrowed(value)) => Ok(value.into()),
			| Ok(ToSqlOutput::Owned(value)) => Ok(value),
			| Ok(_) => Err!("unsupported SQLite parameter: {sql}"),
			| Err(e) => Err!("SQLite parameter: {e}: {sql}"),
		})
		.collect()
}
