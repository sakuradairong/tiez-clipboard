pub struct UserGuard;

impl UserGuard {
    pub fn acquire() -> Result<Self, String> { Ok(Self) }
}
