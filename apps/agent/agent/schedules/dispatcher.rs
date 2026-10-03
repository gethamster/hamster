adam::schedule! {
    cron: "* * * * *",
    run: |args: Box<dyn adam::ScheduleHandlerArgs>| async move {
        system_agent::dispatcher::dispatch(args).await
    },
}
