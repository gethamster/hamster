adam::memory!(adam::MemoryDefinition {
 description:Some("Fresh Foundry facts and source citations filtered for this conversation's actor and audience.".into()),
 namespace:None,
 provider:std::sync::Arc::new(system_agent::memory::FoundryMemory),
 scope:adam::MemoryScopeDefinition::Resolver(std::sync::Arc::new(|ctx|{
  let scope=adam::by_principal(&ctx).map(adam::MemoryScopeValue::One);
  Box::pin(async move{Ok(scope)})
 })),
 visibility:Some(adam::MemoryVisibility::Session),
});
