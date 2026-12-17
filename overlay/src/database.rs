use hbb_common::ResultType;
use std::collections::HashSet;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, RwLock,
};
use tokio_rusqlite::{params, rusqlite, Connection};

#[derive(Clone)]
pub struct Database {
    connections: Arc<Vec<Connection>>,
    next: Arc<AtomicUsize>,
    denied: Arc<RwLock<HashSet<String>>>,
    awaiting: Arc<RwLock<HashSet<String>>>,
    pub(crate) access_change: Arc<hbb_common::tokio::sync::RwLock<()>>,
}

#[derive(Default)]
pub struct Peer {
    pub guid: Vec<u8>,
    pub id: String,
    pub uuid: Vec<u8>,
    pub pk: Vec<u8>,
    pub user: Option<Vec<u8>>,
    pub info: String,
    pub status: Option<i64>,
}

impl Database {
    pub async fn new(url: &str) -> ResultType<Database> {
        let connection_count = std::env::var("MAX_DATABASE_CONNECTIONS")
            .unwrap_or_else(|_| "1".to_owned())
            .parse::<usize>()
            .unwrap_or(1)
            .max(1);
        hbb_common::log::debug!("MAX_DATABASE_CONNECTIONS={connection_count}");
        let mut connections = Vec::with_capacity(connection_count);
        for _ in 0..connection_count {
            connections.push(Connection::open(url).await?);
        }
        let database = Database {
            connections: Arc::new(connections),
            next: Arc::new(AtomicUsize::new(0)),
            denied: Default::default(),
            awaiting: Default::default(),
            access_change: Default::default(),
        };
        database.create_tables().await?;
        database.load_access().await?;
        Ok(database)
    }

    fn connection(&self) -> &Connection {
        let index = self.next.fetch_add(1, Ordering::Relaxed) % self.connections.len();
        &self.connections[index]
    }

    async fn create_tables(&self) -> ResultType<()> {
        self.connection()
            .call(|connection| {
                connection.execute_batch(
                    "
                    create table if not exists peer (
                        guid blob primary key not null,
                        id varchar(100) not null,
                        uuid blob not null,
                        pk blob not null,
                        created_at datetime not null default(current_timestamp),
                        user blob,
                        status tinyint,
                        note varchar(300),
                        info text not null
                    ) without rowid;
                    create table if not exists peer_readmission (
                        guid blob primary key not null,
                        id text not null unique,
                        uuid blob not null
                    ) without rowid;
                    create table if not exists peer_access (
                        guid blob primary key not null,
                        id text not null unique,
                        uuid blob not null
                    ) without rowid;
                    create unique index if not exists index_peer_id on peer (id);
                    create index if not exists index_peer_user on peer (user);
                    create index if not exists index_peer_created_at on peer (created_at);
                    create index if not exists index_peer_status on peer (status);
                    ",
                )?;
                Ok::<_, rusqlite::Error>(())
            })
            .await?;
        Ok(())
    }

    // IDs are unique for the lifetime of this registry. Reload only rows whose
    // full registration still matches, including after an offline DB restore.
    async fn load_access(&self) -> ResultType<()> {
        let (denied, awaiting) = self
            .connection()
            .call(|db| {
                let mut statement = db.prepare(
                    "select a.id from peer_access a join peer p
                 on p.guid = a.guid and p.id = a.id and p.uuid = a.uuid",
                )?;
                let rows = statement.query_map([], |r| r.get::<_, String>(0))?;
                let denied = rows.collect::<Result<HashSet<_>, rusqlite::Error>>()?;
                let mut pending = db.prepare(
                    "select a.id from peer_readmission a join peer p
                     on p.guid = a.guid and p.id = a.id and p.uuid = a.uuid",
                )?;
                let rows = pending.query_map([], |r| r.get::<_, String>(0))?;
                Ok::<_, rusqlite::Error>((denied, rows.collect::<Result<HashSet<_>, _>>()?))
            })
            .await?;
        *self.denied.write().expect("peer access cache") = denied;
        *self.awaiting.write().expect("peer readmission cache") = awaiting;
        Ok(())
    }

    pub(crate) fn blocked(&self, id: &str) -> bool {
        self.denied.read().map_or(true, |ids| ids.contains(id))
    }

    pub(crate) fn awaiting(&self, id: &str) -> bool {
        self.awaiting.read().map_or(true, |ids| ids.contains(id))
    }

    // Only successful full registrations may consume a readmission marker.
    pub(crate) async fn registered_again(&self, id: &str, uuid: &[u8]) -> ResultType<()> {
        if !self.awaiting(id) {
            return Ok(());
        }
        let waiting = self.awaiting.clone();
        let (id, uuid) = (id.to_owned(), uuid.to_vec());
        self.connection()
            .call(move |db| {
                let mut ids = waiting.write().map_err(|_| rusqlite::Error::InvalidQuery)?;
                if db.execute(
                    "delete from peer_readmission where id=?1 and uuid=?2 and guid in
                 (select guid from peer where id=?1 and uuid=?2)",
                    params![id, uuid],
                )? == 1
                {
                    ids.remove(&id);
                }
                Ok::<_, rusqlite::Error>(())
            })
            .await?;
        Ok(())
    }

    pub(crate) async fn set_access(
        &self,
        id: String,
        uuid: Vec<u8>,
        blocked: bool,
    ) -> ResultType<bool> {
        let denied = self.denied.clone();
        let waiting = self.awaiting.clone();
        Ok(self
            .connection()
            .call(move |db| {
                // Serialize writers across SQLite connections. Publish to readers
                // inside the DB job even if the caller times out awaiting the ACK.
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let valid: bool = tx.query_row(
                    "select exists(select 1 from peer where id=?1 and uuid=?2 and length(pk)>0
                 and (status is null or status<>0))",
                    params![id, uuid],
                    |row| row.get(0),
                )?;
                if !valid {
                    return Ok::<_, rusqlite::Error>(false);
                }
                let mut released = false;
                if blocked {
                    tx.execute("delete from peer_readmission where id=?1", params![id])?;
                    tx.execute(
                        "insert or replace into peer_access(guid,id,uuid)
                            select guid,id,uuid from peer where id=?1 and uuid=?2",
                        params![id, uuid],
                    )?;
                } else {
                    released = tx.execute(
                        "insert or replace into peer_readmission(guid,id,uuid)
                         select guid,id,uuid from peer_access where id=?1 and uuid=?2",
                        params![id, uuid],
                    )? == 1;
                    tx.execute(
                        "delete from peer_access where id=?1 and uuid=?2",
                        params![id, uuid],
                    )?;
                }
                let mut ids = denied.write().map_err(|_| rusqlite::Error::InvalidQuery)?;
                let mut pending = waiting.write().map_err(|_| rusqlite::Error::InvalidQuery)?;
                tx.commit()?;
                if blocked {
                    pending.remove(&id);
                    ids.insert(id);
                } else {
                    ids.remove(&id);
                    if released {
                        pending.insert(id);
                    }
                }
                Ok(true)
            })
            .await?)
    }

    pub async fn get_peer(&self, id: &str) -> ResultType<Option<Peer>> {
        let id = id.to_owned();
        Ok(self
            .connection()
            .call(move |connection| {
                let mut statement = connection.prepare(
                    "select guid, id, uuid, pk, user, status, info from peer where id = ?1",
                )?;
                let mut rows = statement.query(params![id])?;
                let peer = match rows.next()? {
                    Some(row) => Some(Peer {
                        guid: row.get(0)?,
                        id: row.get(1)?,
                        uuid: row.get(2)?,
                        pk: row.get(3)?,
                        user: row.get(4)?,
                        status: row.get(5)?,
                        info: row.get(6)?,
                    }),
                    None => None,
                };
                Ok::<_, rusqlite::Error>(peer)
            })
            .await?)
    }

    pub async fn insert_peer(
        &self,
        id: &str,
        uuid: &[u8],
        pk: &[u8],
        info: &str,
    ) -> ResultType<Vec<u8>> {
        let guid = uuid::Uuid::new_v4().as_bytes().to_vec();
        let id = id.to_owned();
        let uuid = uuid.to_vec();
        let pk = pk.to_vec();
        let info = info.to_owned();
        Ok(self
            .connection()
            .call(move |connection| {
                connection.execute(
                    "insert into peer(guid, id, uuid, pk, info) values(?1, ?2, ?3, ?4, ?5)",
                    params![&guid, id, uuid, pk, info],
                )?;
                Ok::<_, rusqlite::Error>(guid)
            })
            .await?)
    }

    pub async fn update_pk(
        &self,
        guid: &Vec<u8>,
        id: &str,
        pk: &[u8],
        info: &str,
    ) -> ResultType<()> {
        let guid = guid.clone();
        let id = id.to_owned();
        let pk = pk.to_vec();
        let info = info.to_owned();
        self.connection()
            .call(move |connection| {
                connection.execute(
                    "update peer set id=?1, pk=?2, info=?3 where guid=?4",
                    params![id, pk, info, guid],
                )?;
                Ok::<_, rusqlite::Error>(())
            })
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use hbb_common::tokio;
    #[test]
    fn test_insert() {
        insert();
    }

    #[tokio::main(flavor = "multi_thread")]
    async fn insert() {
        let directory = tempfile::tempdir().unwrap();
        let database_path = directory.path().join("test.sqlite3");
        let db = super::Database::new(database_path.to_str().unwrap())
            .await
            .unwrap();
        let mut jobs = vec![];
        for i in 0..10000 {
            let cloned = db.clone();
            let id = i.to_string();
            let a = tokio::spawn(async move {
                let empty_vec = Vec::new();
                cloned
                    .insert_peer(&id, &empty_vec, &empty_vec, "")
                    .await
                    .unwrap();
            });
            jobs.push(a);
        }
        for i in 0..10000 {
            let cloned = db.clone();
            let id = i.to_string();
            let a = tokio::spawn(async move {
                cloned.get_peer(&id).await.unwrap();
            });
            jobs.push(a);
        }
        for result in hbb_common::futures::future::join_all(jobs).await {
            result.unwrap();
        }
    }
}
