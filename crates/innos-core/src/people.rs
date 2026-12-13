use crate::auth::{ADMIN, STANDARD};

pub fn valid_role(role: &str) -> bool {
    role == ADMIN || role == STANDARD
}
