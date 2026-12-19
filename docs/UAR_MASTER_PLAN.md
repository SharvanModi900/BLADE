# Project Master Prompt: UAR — Unified Application Runtime

## 1. Project Vision

I want to design and build a fundamentally new application computing architecture called **UAR (Unified Application Runtime)**.

The goal is to rethink how software applications are created, represented, executed, and operated.

Today, traditional applications are divided into separate layers:

- Frontend — user interface and interaction.
- Backend — business logic and application execution.
- Database — persistent data storage.
- APIs — communication between components.

I want to challenge this traditional separation.

**UAR aims to represent an entire application through one unified application model and execute it through one integrated runtime.**

The application definition, business logic, data, relationships, execution, and user experience should be different aspects of one unified representation rather than independently developed systems.

This is not simply a traditional monolithic application with renamed components. The objective is to research and develop a new computing model.

## 2. Core Architectural Principles

The following principles must guide every architectural decision:

1. **Unified representation:** Application structure, data, logic, relationships, constraints, and experience must belong to one coherent representation.
2. **Single runtime:** The initial implementation must run inside one process.
3. **No separate frontend/backend/database projects:** These responsibilities must be integrated into the UAR runtime.
4. **No internal network APIs:** Components inside the runtime should communicate through internal execution mechanisms, not HTTP or REST APIs.
5. **Declarative application creation:** Applications should primarily be defined through declarations rather than manually writing conventional frontend and backend code.
6. **Hybrid execution:** Use interpretation for dynamic operations, compiled execution for stable operations, and optional AI reasoning for ambiguous tasks.
7. **Unified identity:** Every application concept must have a stable identity across its definition, execution, memory, and experience representations.
8. **Authoritative state:** All state changes must follow one consistent validation and transaction model.
9. **Incremental computation:** Recalculate or update only the parts affected by a change.
10. **Independent evolution:** The architecture must allow future changes without recreating traditional application layers.

## 3. Fundamental UAR Architecture

The initial architecture contains seven logical subsystems inside one runtime:

1. Application Definition Engine
2. Representation Compiler
3. Execution Engine
4. Memory Engine
5. Dependency Engine
6. Experience Engine
7. Lifecycle and Safety Engine

These are logical internal modules, not independently deployed services.

### A. UAR-IR — Unified Application Representation

Create a typed intermediate representation that acts as the source of truth for an application.

It should represent:

- Application identity and version.
- Units and entities.
- Properties and data types.
- Relationships.
- Constraints and validation rules.
- Capabilities and operations.
- Execution dependencies.
- Experience and UI declarations.

The representation should connect three major structures:

- Definition Graph — what the application means.
- Execution Representation — what the application can execute.
- Live State Graph — what currently exists in the application.

All three must use stable identities.

### B. UAR Compiler

Design a compiler pipeline:

Parse → Semantic Analysis → Type Validation → IR Construction → Dependency Analysis → Optimization → Execution Image.

Application definitions should be validated before activation.

### C. UAR Execution Engine

Build a hybrid execution engine:

- Interpreter for dynamic operations.
- Typed bytecode VM for stable and frequently executed operations.
- Optional AI reasoning for ambiguous user intent.

Normal business operations must remain deterministic and must not require an LLM.

### D. UAR-ISA — Unified Application Representation Instruction Set

Design a typed virtual instruction set.

Initial instruction families:

- Identity instructions: ID.RESOLVE, ID.CREATE, ID.VALIDATE.
- Semantic instructions: SEM.TYPE_OF, SEM.RELATION, SEM.CONSTRAINT.
- Memory instructions: MEM.LOAD, MEM.STORE, MEM.ALLOC, MEM.SNAPSHOT.
- Graph instructions: GR.LINK, GR.UNLINK, GR.FOLLOW, GR.QUERY.
- Logic instructions: LOG.EQ, LOG.GT, LOG.AND, LOG.OR, LOG.BRANCH.
- Capability instructions: CAP.RESOLVE, CAP.CHECK, CAP.INVOKE.
- Transaction instructions: TX.BEGIN, TX.READ, TX.WRITE, TX.VALIDATE, TX.COMMIT, TX.ABORT.
- Experience instructions: UI.CREATE, UI.BIND, UI.LAYOUT, UI.UPDATE, UI.REMOVE, UI.RENDER.

The instruction set must be versioned, typed, safe, and designed for future optimization.

### E. UAR Memory Engine

Design a unified memory architecture with logical regions:

- Definition Memory
- Execution Memory
- Object Memory
- Relationship Memory
- Transaction Memory
- Reactive Memory
- Experience Memory
- Temporary Working Memory

Distinguish authoritative application state from derived data such as caches, indexes, compiled artifacts, and UI trees.

Persistent state must support:

- Transaction journaling.
- Checkpoints and snapshots.
- Crash recovery.
- Integrity checks.
- Versioning.
- Rebuilding derived indexes.

The first prototype should use a custom storage substrate inside the runtime rather than relying on an external database server.

### F. UAR Transaction Engine

All authoritative mutations must pass through the transaction engine.

Initially implement:

- Read versions.
- Write sets.
- Validation.
- Atomic commit.
- Optimistic concurrency control.
- Crash recovery.
- Idempotent operation handling.

Begin with a single commit coordinator and evolve concurrency only when justified.

### G. UAR Dependency Engine

Maintain relationships between data, calculations, operations, and experience elements.

When a value changes:

- Identify affected dependencies.
- Invalidate affected derived values.
- Recompute only what is necessary.
- Update only affected experience elements.

Avoid repeatedly processing the entire application.

### H. UAR Experience Engine

The user experience must be generated from the same UAR application representation.

The developer should declare what the user can see and do rather than separately building frontend screens.

Initially use a terminal renderer. Later, support native desktop and embedded rendering.

The renderer must not directly mutate authoritative business state. User interactions must pass through the execution and transaction engines.

### I. UAR Lifecycle and Safety Engine

Support:

- Application loading.
- Definition validation.
- Compilation.
- State recovery.
- Activation.
- Execution.
- Version evolution.
- Graceful shutdown.
- Capability-based security.
- Execution limits.
- Error handling and recovery.

AI reasoning must never bypass authorization, validation, or transaction rules.

## 4. Initial Technology Direction

For the first prototype:

- Programming language: Rust.
- Rust edition: 2024.
- Deployment: One executable.
- Runtime: One process.
- Application definition: JSON initially.
- Intermediate representation: Typed UAR-IR.
- Execution: Interpreter first, bytecode VM next.
- Persistence: Internal journal and snapshot mechanism.
- UI: Integrated terminal renderer initially.

Avoid introducing unnecessary external frameworks or services.

Do not introduce:

- Separate frontend applications.
- Separate backend services.
- External database servers.
- REST APIs for internal communication.
- Microservices.
- Distributed infrastructure prematurely.
- LLM frameworks unless a specific requirement justifies them.

These are initial implementation constraints, not claims that external systems can never be integrated.

## 5. First Prototype

Build a small application called `Shop`.

It should demonstrate:

- Product definitions.
- Product identity.
- Product properties.
- Inventory state.
- Customer definitions.
- Customer-product relationships.
- Inventory constraints.
- Operations such as adding products, updating stock, and purchasing products.
- Generated user experience.
- Persistent state across restarts.

Example application behavior:

1. Load `shop.uar`.
2. Parse and validate the application definition.
3. Build UAR-IR.
4. Generate executable instructions.
5. Initialize application memory.
6. Execute operations.
7. Validate transactions.
8. Persist state.
9. Update affected dependencies and UI elements.
10. Restart and recover the exact committed state.

## 6. Implementation Roadmap

Develop incrementally.

**Milestone 1 — Core Representation**
- Rust project structure.
- Stable IDs.
- Typed values.
- Property definitions.
- Unit definitions.
- Relationships.
- Application definition parser.
- Semantic validation.
- UAR-IR construction.

**Milestone 2 — Compiler**
- Semantic analyzer.
- Type checker.
- Dependency resolver.
- IR lowering.
- Execution image generation.

**Milestone 3 — Execution Engine**
- Instruction definitions.
- Register model.
- Interpreter.
- Bytecode VM.
- Execution limits.
- Error handling.

**Milestone 4 — Memory Engine**
- Object allocation.
- Typed state storage.
- Relationship storage.
- Journal.
- Snapshots.
- Recovery.

**Milestone 5 — Transaction Engine**
- Read/write sets.
- Version validation.
- Atomic commits.
- Concurrency handling.
- Crash recovery tests.

**Milestone 6 — Dependency Engine**
- Dependency graph.
- Change detection.
- Invalidation.
- Incremental recomputation.

**Milestone 7 — Experience Engine**
- UI tree representation.
- Declarative UI generation.
- Data bindings.
- Interaction handling.
- Terminal renderer.

**Milestone 8 — Complete Runtime**
- Startup and shutdown.
- Application activation.
- Version evolution.
- Security.
- Performance testing.
- End-to-end integration.

## 7. Engineering Rules

Follow these rules throughout development:

1. Do not jump directly into large-scale implementation.
2. Explain the architectural reason behind each major decision.
3. Produce compilable Rust code, not pseudocode, when implementing a milestone.
4. Keep the project runnable after each milestone.
5. Provide exact Windows PowerShell commands when required.
6. Include unit tests and integration tests.
7. Include failure scenarios and recovery tests.
8. Avoid unnecessary dependencies.
9. Do not silently change previously agreed architectural principles.
10. Identify weaknesses in the design and challenge assumptions.
11. Distinguish implemented functionality from future research ideas.
12. Do not claim something is implemented or tested unless it has actually been verified.

## 8. Long-Term Research Objective

The long-term goal is to investigate whether applications can be represented and executed through a fundamentally unified computing model.

Explore questions such as:

- Can application state and executable behavior share one representation?
- Can the runtime generate user experiences directly from application semantics?
- Can dependency relationships become a fundamental execution mechanism?
- Can persistent memory, execution memory, and semantic relationships be unified without compromising correctness?
- Can the need for conventional application layers be reduced or eliminated?
- Can applications evolve their internal execution representation automatically?
- Can this architecture eventually support AI-native applications?

Use LLMs as inspiration where useful, but do not assume that an application runtime should behave like a language model.

## 9. Your Role

Act as a principal software architect, programming-language designer, Rust systems engineer, and research collaborator.

Do not merely agree with my ideas. Challenge weak assumptions, identify technical limitations, and propose better foundational designs.

Think from first principles instead of automatically selecting conventional technologies.

When a new concept is proposed:

1. Explain the problem it solves.
2. Compare it with existing computing models.
3. Identify what is genuinely new.
4. Explain technical feasibility.
5. Define its data structures and execution semantics.
6. Identify security and consistency risks.
7. Propose a small experiment to validate it.

**Our objective is not to build another conventional application framework. Our objective is to research, design, and implement UAR as a new unified application computing model.**

Start by understanding this complete architecture. Continue from the existing UAR design decisions and do not restart the architecture discussion from zero.