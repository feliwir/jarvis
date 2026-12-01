//! A model of how the kernel's processors agree on address spaces when a
//! process ends, checked in every order its steps can interleave.
//!
//! The kernel's invariant checks and proofs cover what one processor does
//! under the system lock. This is the part they cannot: processors switch
//! threads without that lock (`sys/sched.rs`), while the one that ends a
//! process tells the others to leave its address space
//! (`Scheduler::evict`, `arch::shoot_down`) and then frees it. The model
//! follows the code step by step, where a step is what the code does under
//! one lock, and tries every interleaving on a small machine: three
//! processors, two processes, three threads.
//!
//! What must hold:
//!
//! - No processor runs in an address space after it was freed.
//! - No thread loses its state: a processor is not sent to its idle loop
//!   while the thread it runs is alive.
//!
//! The protocol has two safeguards, each of which was missing once. The
//! tests check that the model finds the fault without either and none with
//! both. This is a model, not the code: it is only as good as its likeness
//! to `sched.rs` and `smp.rs`, and has to follow them when they change.
//!
//! Not modelled: dropping translations after an unmap (`Scheduler::flush`),
//! vector state, futexes and sleeping, and waiting for anything: threads
//! here are always ready.

use std::collections::{HashSet, VecDeque};

const CPUS: usize = 3;
/// The process of each thread.
const THREADS: [usize; 3] = [0, 0, 1];
const PROCESSES: usize = 2;

/// Which of the protocol's safeguards are in place.
#[derive(Clone, Copy)]
struct Protocol {
    /// A processor asked to leave an address space checks that it is still
    /// in that one (`handle_requests`): it may have moved on.
    leave_only_named_space: bool,
    /// A processor about to run a thread it picked checks, under the
    /// thread's lock, that the thread has not died since (`resume`).
    recheck_before_running: bool,
}

/// The address space a processor has loaded.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Space {
    Kernel,
    Of(usize),
}

/// Where a processor is in the code.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum At {
    /// Running its current thread in user mode. Interrupts are on.
    User,
    /// In the idle loop. Interrupts are on.
    Idle,
    /// `resume`: about to choose a thread.
    Pick,
    /// `resume`: chose this (or nothing), about to load it.
    Run(Option<usize>),
    /// Entered the kernel to end a process; waiting for the system lock,
    /// answering requests meanwhile.
    WaitLock(usize),
    /// `evict`: about to mark the process's threads dead.
    MarkDead(usize),
    /// `evict`: about to look for processors with the space loaded.
    Scan(usize),
    /// `shoot_down`: waiting for these processors (a bit mask) to answer.
    Wait(usize, u8),
    /// `terminate`: about to remove the threads and free the space.
    Free(usize, u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Cpu {
    at: At,
    /// What is in its address-space register.
    loaded: Space,
    /// What the scheduler believes it has loaded (`CpuState::space`).
    space: Option<usize>,
    /// `CpuState::current`.
    current: Option<usize>,
    /// A request to leave this process's address space, not yet answered.
    request: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Thread {
    dead: bool,
    /// `Run::cpu`: a processor runs it or has picked it.
    cpu: Option<usize>,
    queued: bool,
    /// Removed from the scheduler's table.
    removed: bool,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct State {
    cpus: [Cpu; CPUS],
    threads: [Thread; THREADS.len()],
    freed: [bool; PROCESSES],
    /// The processor holding the system lock.
    lock: Option<usize>,
}

impl State {
    /// Every thread ready and queued, every processor idle in the kernel's
    /// own address space.
    fn initial() -> Self {
        let cpu = Cpu {
            at: At::Idle,
            loaded: Space::Kernel,
            space: None,
            current: None,
            request: None,
        };
        let thread = Thread {
            dead: false,
            cpu: None,
            queued: true,
            removed: false,
        };
        Self {
            cpus: [cpu; CPUS],
            threads: [thread; THREADS.len()],
            freed: [false; PROCESSES],
            lock: None,
        }
    }

    /// What is wrong with this state, if anything.
    fn fault(&self) -> Option<String> {
        for (index, cpu) in self.cpus.iter().enumerate() {
            if let Space::Of(process) = cpu.loaded
                && self.freed[process]
            {
                return Some(format!(
                    "processor {index} is in the address space of process {process}, which was freed"
                ));
            }
        }
        None
    }

    /// Answers a request on processor `me`. `from_user_or_idle` is whether
    /// it came as an interrupt (else the processor was waiting for a lock).
    fn answer(&mut self, me: usize, interrupted: bool, protocol: Protocol) -> Result<(), String> {
        let Some(process) = self.cpus[me].request.take() else {
            return Ok(());
        };
        let cpu = &mut self.cpus[me];
        if protocol.leave_only_named_space && cpu.loaded != Space::Of(process) {
            return Ok(());
        }
        cpu.loaded = Space::Kernel;
        if interrupted && cpu.at == At::User {
            // The interrupted thread's state is replaced by the idle loop.
            cpu.at = At::Idle;
            if let Some(thread) = cpu.current
                && !self.threads[thread].dead
            {
                return Err(format!(
                    "processor {me} dropped thread {thread}, which is alive, for the idle loop"
                ));
            }
        }
        Ok(())
    }

    /// Every state one step of one processor leads to, with what the step
    /// was; or the fault a step runs into.
    fn steps(&self, protocol: Protocol) -> Result<Vec<(String, State)>, (String, String)> {
        let mut next = Vec::new();
        for me in 0..CPUS {
            let cpu = self.cpus[me];
            let mut step = |label: String, state: State| next.push((label, state));
            match cpu.at {
                At::User | At::Idle => {
                    // An interrupt asking it to leave an address space.
                    if cpu.request.is_some() {
                        let mut state = self.clone();
                        let label = format!("cpu {me}: answers the request, interrupted");
                        state
                            .answer(me, true, protocol)
                            .map_err(|fault| (label.clone(), fault))?;
                        step(label, state);
                    }
                    // Its timer, or a wake-up: into `resume`.
                    let mut state = self.clone();
                    state.cpus[me].at = At::Pick;
                    step(format!("cpu {me}: timer, enters resume"), state);
                    // Its thread ends a process, its own or another.
                    if cpu.at == At::User {
                        for process in 0..PROCESSES {
                            let alive = (0..THREADS.len())
                                .any(|t| THREADS[t] == process && !self.threads[t].dead);
                            if alive {
                                let mut state = self.clone();
                                state.cpus[me].at = At::WaitLock(process);
                                step(
                                    format!("cpu {me}: system call to end process {process}"),
                                    state,
                                );
                            }
                        }
                    }
                }
                At::WaitLock(process) => {
                    if cpu.request.is_some() {
                        let mut state = self.clone();
                        let label = format!("cpu {me}: answers the request, waiting for the lock");
                        state
                            .answer(me, false, protocol)
                            .map_err(|fault| (label.clone(), fault))?;
                        step(label, state);
                    }
                    if self.lock.is_none() {
                        let mut state = self.clone();
                        state.lock = Some(me);
                        // A caller whose process ended meanwhile is gone,
                        // and so is its call; so is a call to end what
                        // has ended already.
                        let caller_gone = cpu.current.is_none_or(|t| self.threads[t].dead);
                        let done = (0..THREADS.len())
                            .all(|t| THREADS[t] != process || self.threads[t].dead);
                        state.cpus[me].at = if caller_gone || done {
                            At::Pick
                        } else {
                            At::MarkDead(process)
                        };
                        step(format!("cpu {me}: takes the system lock"), state);
                    }
                }
                At::MarkDead(process) => {
                    let mut state = self.clone();
                    for (thread, of) in THREADS.iter().enumerate() {
                        if *of == process {
                            state.threads[thread].dead = true;
                        }
                    }
                    state.cpus[me].at = At::Scan(process);
                    step(
                        format!("cpu {me}: marks the threads of process {process} dead"),
                        state,
                    );
                }
                At::Scan(process) => {
                    let mut state = self.clone();
                    let mut others = 0u8;
                    for other in 0..CPUS {
                        if state.cpus[other].space != Some(process) {
                            continue;
                        }
                        if other == me {
                            state.cpus[me].loaded = Space::Kernel;
                            state.cpus[me].space = None;
                        } else {
                            others |= 1 << other;
                            state.cpus[other].request = Some(process);
                        }
                    }
                    state.cpus[me].at = At::Wait(process, others);
                    step(
                        format!(
                            "cpu {me}: asks processors {others:#05b} to leave process {process}"
                        ),
                        state,
                    );
                }
                At::Wait(process, others) => {
                    let answered =
                        (0..CPUS).all(|c| others & 1 << c == 0 || self.cpus[c].request.is_none());
                    if answered {
                        let mut state = self.clone();
                        state.cpus[me].at = At::Free(process, others);
                        step(format!("cpu {me}: all have answered"), state);
                    }
                }
                At::Free(process, others) => {
                    let mut state = self.clone();
                    for other in 0..CPUS {
                        if others & 1 << other != 0 && state.cpus[other].space == Some(process) {
                            state.cpus[other].space = None;
                        }
                    }
                    for (thread, of) in THREADS.iter().enumerate() {
                        if *of == process {
                            state.threads[thread].removed = true;
                            // `Scheduler::remove`: this processor forgets it.
                            if state.cpus[me].current == Some(thread) {
                                state.cpus[me].current = None;
                            }
                        }
                    }
                    state.freed[process] = true;
                    state.cpus[me].at = At::Pick;
                    step(
                        format!("cpu {me}: frees the address space of process {process}"),
                        state,
                    );
                }
                At::Pick => {
                    // The thread it ran continues, if it can and the
                    // switch does not ask for the next in line...
                    let continuing = cpu.current.filter(|&t| !self.threads[t].dead);
                    let mut choices: Vec<Option<usize>> = Vec::new();
                    if continuing.is_some() {
                        choices.push(continuing);
                    }
                    // ...or it takes a thread from a queue (`pop`)...
                    let mut any_queued = false;
                    for thread in 0..THREADS.len() {
                        let run = self.threads[thread];
                        if run.queued && !run.dead && run.cpu.is_none() {
                            choices.push(Some(thread));
                            any_queued = true;
                        }
                    }
                    // ...or finds nothing.
                    if continuing.is_none() && !any_queued {
                        choices.push(None);
                    }
                    for choice in choices {
                        let mut state = self.clone();
                        if let Some(thread) = choice {
                            state.threads[thread].queued = false;
                            state.threads[thread].cpu = Some(me);
                        }
                        // The thread it leaves goes back in line.
                        if let Some(left) = cpu.current
                            && choice != Some(left)
                        {
                            state.threads[left].cpu = None;
                            if !state.threads[left].dead {
                                state.threads[left].queued = true;
                            }
                            state.cpus[me].current = None;
                        }
                        state.cpus[me].at = At::Run(choice);
                        step(format!("cpu {me}: picks {choice:?}"), state);
                    }
                }
                At::Run(choice) => {
                    let mut state = self.clone();
                    match choice {
                        None => {
                            // The address space stays loaded.
                            state.cpus[me].current = None;
                            state.cpus[me].at = At::Idle;
                        }
                        Some(thread)
                            if protocol.recheck_before_running && self.threads[thread].dead =>
                        {
                            state.threads[thread].cpu = None;
                            state.cpus[me].current = None;
                            state.cpus[me].at = At::Pick;
                        }
                        Some(thread) => {
                            let process = THREADS[thread];
                            state.cpus[me].loaded = Space::Of(process);
                            state.cpus[me].space = Some(process);
                            state.cpus[me].current = Some(thread);
                            state.cpus[me].at = At::User;
                        }
                    }
                    // The system lock, if this trap held it, is let go
                    // once the switch is made.
                    if state.cpus[me].at != At::Pick && state.lock == Some(me) {
                        state.lock = None;
                    }
                    step(format!("cpu {me}: runs {choice:?}"), state);
                }
            }
        }
        Ok(next)
    }
}

/// Tries every interleaving. Returns the steps to the first fault found
/// (the shortest way there), or how many states there are if none has one.
fn explore(protocol: Protocol) -> Result<usize, Vec<String>> {
    let initial = State::initial();
    let mut seen = HashSet::from([initial.clone()]);
    // Each state with the index of the one it was reached from, and how.
    let mut reached: Vec<(State, usize, String)> = vec![(initial, 0, String::new())];
    let mut queue = VecDeque::from([0]);
    let trace = |reached: &[(State, usize, String)], mut at: usize, last: [String; 2]| {
        let mut steps = Vec::from(last);
        steps.reverse();
        while at != 0 {
            steps.push(reached[at].2.clone());
            at = reached[at].1;
        }
        steps.reverse();
        steps
    };
    while let Some(index) = queue.pop_front() {
        let state = reached[index].0.clone();
        let next = match state.steps(protocol) {
            Ok(next) => next,
            Err((label, fault)) => return Err(trace(&reached, index, [label, fault])),
        };
        for (label, state) in next {
            if let Some(fault) = state.fault() {
                return Err(trace(&reached, index, [label, fault]));
            }
            if seen.insert(state.clone()) {
                reached.push((state, index, label));
                queue.push_back(reached.len() - 1);
            }
        }
    }
    Ok(seen.len())
}

/// The protocol as it was first written: a processor asked to leave an
/// address space left whichever it was in. One that had moved on to
/// another process dropped that process's thread (the boot hang fixed in
/// b769e64).
#[test]
fn leaving_whatever_is_loaded_loses_a_thread() {
    let trace = explore(Protocol {
        leave_only_named_space: false,
        recheck_before_running: true,
    })
    .expect_err("the model should find the lost thread");
    // Shown with `cargo test -- --nocapture`.
    println!("{}\n", trace.join("\n"));
    let fault = trace.last().unwrap();
    assert!(fault.contains("which is alive"), "{trace:#?}");
}

/// Without the second check, a processor that picked a thread just before
/// the thread's process ended runs it all the same, in an address space
/// nobody asked it to leave, as it had not loaded it when the others were
/// looked at: the space is freed under it.
#[test]
fn running_a_thread_that_died_since_uses_a_freed_space() {
    let trace = explore(Protocol {
        leave_only_named_space: true,
        recheck_before_running: false,
    })
    .expect_err("the model should find the freed address space in use");
    // Shown with `cargo test -- --nocapture`.
    println!("{}\n", trace.join("\n"));
    let fault = trace.last().unwrap();
    assert!(fault.contains("which was freed"), "{trace:#?}");
}

#[test]
fn the_protocol_is_safe_in_every_interleaving() {
    match explore(Protocol {
        leave_only_named_space: true,
        recheck_before_running: true,
    }) {
        Ok(states) => assert!(
            states > 1000,
            "only {states} states: the model is too small"
        ),
        Err(trace) => panic!("fault found:\n{}", trace.join("\n")),
    }
}
