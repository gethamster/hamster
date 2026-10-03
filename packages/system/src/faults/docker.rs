use super::*;
pub(super) struct Docker {
    pub name: String,
    owner: String,
}
impl Docker {
    pub fn command(args: &[&str]) -> Result<Vec<u8>> {
        let mut command = Command::new("docker");
        command.args(args);
        bounded(command, Duration::from_secs(30))
    }
    pub fn new(name: &str, owner: &str) -> Self {
        Self {
            name: name.into(),
            owner: owner.into(),
        }
    }
    pub fn inspect(&self) -> Result<Value> {
        let values: Value = serde_json::from_slice(&Self::command(&["inspect", &self.name])?)?;
        let value = values[0].clone();
        owned(&value, &self.owner)?;
        Ok(value)
    }
    pub fn cleanup(&self) -> Result<()> {
        let names = String::from_utf8(Self::command(&["ps", "-a", "--format", "{{.Names}}"])?)?;
        if !names.lines().any(|name| name == self.name) {
            return Ok(());
        }
        self.inspect()?;
        Self::command(&["rm", "-f", "-v", &self.name])?;
        Ok(())
    }
    pub fn exec(&self, args: &[&str]) -> Result<Vec<u8>> {
        self.inspect()?;
        let mut command = Command::new("docker");
        command.args(["exec", &self.name]);
        command.args(args);
        bounded(command, Duration::from_secs(20))
    }
    pub fn call(&self, method: &str, args: Value) -> Result<Value> {
        let request = serde_json::to_string(&args)?;
        serde_json::from_slice(&self.exec(&[
            "horde",
            "--data-dir",
            "/fixture/data",
            "call",
            method,
            &request,
        ])?)
        .map_err(Into::into)
    }
}
