pub fn ring(person: &str) -> String {
    format!("innos-ring/{person}")
}

pub fn password(person: &str) -> String {
    format!("innos-ring/{person}/password")
}

pub fn account(cloud_id: &str, account: &str) -> String {
    format!("innos-vault/{cloud_id}/account/{account}")
}

pub fn holder(cloud_id: &str, holder: &str) -> String {
    format!("innos-vault/{cloud_id}/holder/{holder}")
}

pub fn wrap(vault: &str, person: &str) -> String {
    format!("innos-locked/{vault}/person/{person}")
}

pub fn item(vault: &str, item: &str) -> String {
    format!("innos-locked/{vault}/item/{item}")
}
