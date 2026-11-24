use crate::protocol::api::{Api};
use uuid::Uuid;

pub fn run() {
    let uuid: Uuid = Uuid::parse_str("4f029624-7fbb-4734-8d1e-d48f96f915c3").unwrap();
    let mut api: Api = Api::new(uuid).unwrap();

    let access = api.connect("127.0.0.1", 6879).unwrap();
    println!("{:?}", access);

    api.save_key("./clientkey");
    api.disconnect();
}
