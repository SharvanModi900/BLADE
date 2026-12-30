# UAR — Unified Application Runtime

**A new computing model for building, executing, and interacting with applications.**

UAR (Unified Application Runtime) is an attempt to rethink how software applications are represented, executed, and delivered.

Traditional application development separates an application into multiple independent layers:

- Frontend
- Backend
- API
- Database
- Business logic
- Rendering engine
- Infrastructure

These layers require separate representations, communication mechanisms, synchronization, and integration.

UAR explores a different approach: **representing an application as one unified system and executing it through an integrated runtime.**

The objective is to reduce architectural fragmentation and establish a computing model where application definitions, state, logic, constraints, dependencies, transactions, and presentation can operate within a coherent execution environment.

---

# 1. Vision

The long-term objective of UAR is to create a new application computing architecture that moves beyond conventional frontend/backend/database separation.

Instead of building multiple independently connected systems, developers define an application through a unified declarative representation.

The UAR runtime interprets and executes that representation.

An application should be able to define:

- Its data structures.
- Its relationships.
- Its business properties.
- Its derived values.
- Its constraints.
- Its operations.
- Its permissions and capabilities.
- Its user interface.
- Its dependencies and state transitions.

These elements should be understood and managed as parts of one application model.

**The application should be the primary unit of computing, not a collection of independently deployed software layers.**

# 2. Problems UAR Attempts to Address

## 2.1 Architectural fragmentation

Traditional applications commonly require separate frontend, backend, database, API, and infrastructure systems.

Each introduces its own abstractions and operational requirements.

UAR aims to reduce this fragmentation through a unified application representation and integrated execution model.

## 2.2 Excessive application glue code

Developers frequently write repetitive code to connect:

- UI events to API requests.
- API requests to business logic.
- Business logic to database operations.
- Database changes to frontend state.
- Frontend state to rendering updates.

UAR aims to make these relationships part of the application model rather than requiring developers to manually maintain every connection.

## 2.3 State synchronization complexity

Maintaining consistency between application state, business logic, database records, and UI state is difficult.

UAR aims to establish a unified state model with explicit dependencies, transactional changes, and controlled recomputation.

## 2.4 Uncontrolled execution and security

Traditional application architectures distribute execution and permissions across multiple components.

UAR aims to make capabilities, execution boundaries, constraints, and resource limits explicit within the runtime.

## 2.5 Dependence on repetitive code generation

UAR is not primarily an AI code-generation framework.

Its objective is to reduce repetitive implementation work through a more expressive computing model.

AI may eventually interact with UAR applications, but the runtime should remain deterministic and enforceable independently of AI-generated decisions.

# 3. Core Architectural Principles

### 3.1 Unified Application Representation

An application should have one coherent representation covering its data, logic, relationships, constraints, operations, and presentation.

### 3.2 Integrated Runtime

The runtime should coordinate application execution, state management, transactions, dependency tracking, and presentation without requiring separate application-specific backend services.

### 3.3 Declarative Application Definition

Developers should describe what an application represents and how it behaves instead of manually implementing every execution detail.

### 3.4 Deterministic Execution

Application instructions should execute under defined semantics, resource limits, validation rules, and capability restrictions.

### 3.5 Incremental Computation

When application state changes, only affected dependencies and derived values should need recomputation.

### 3.6 Transactional State

Application mutations should be validated and committed consistently, with recovery mechanisms for failures.

### 3.7 Native Presentation

UAR should eventually support native visual rendering through DVR (Direct Visual Runtime), reducing dependence on traditional browser rendering technologies.

### 3.8 Security by Design

Applications should operate within explicit capability boundaries, with controlled access to memory, resources, and operations.

# 4. Architecture

UAR is organized around an integrated runtime.

The intended architecture consists of the following subsystems.

## 4.1 Application Definition

The declarative application model describes:

- Units and entities.
- Properties and attributes.
- Relationships.
- Derived properties.
- Constraints.
- Operations.
- Bindings.
- Capabilities.
- Presentation definitions.

Example conceptual application:

```text
unit Product {
    property sku: String
    property name: String
    property price: Decimal
    property stock: Integer
    property reserved: Integer

    derived available =
        stock - reserved

    constraint stock_covers_reservation:
        stock >= reserved
}
```

This is an illustrative representation of the application model.

## 4.2 Compiler and Application Image

The compiler transforms application definitions into an executable representation.

The intended pipeline:

```text
Declarative Application
          |
          v
     Parser
          |
          v
     Semantic Analysis
          |
          v
 Dependency Analysis
          |
          v
   Instruction Lowering
          |
          v
     UAR Image
          |
          v
    Runtime Execution
```

The UAR Image provides a structured representation of application definitions, dependencies, constraints, and executable instructions.

## 4.3 Execution Engine

The execution engine is responsible for executing application instructions.

Responsibilities include:

- Instruction interpretation.
- Memory access.
- Value evaluation.
- Operation execution.
- Constraint evaluation.
- Capability checks.
- Execution limits.
- Controlled state mutation.

The objective is to provide a defined execution environment independent of conventional application code generation.

## 4.4 Memory and State Engine

The memory engine manages application state and relationships.

Responsibilities include:

- Entity storage.
- Property access.
- Relationship traversal.
- State mutation.
- Identity management.
- Persistent state.
- Recovery.

Application state should remain independent of the lifetime of a runtime process.

## 4.5 Dependency and Reactive Engine

The dependency engine identifies relationships between application properties and derived values.

When an input changes, the runtime should determine which dependent values and presentation elements require updates.

This enables incremental recomputation instead of repeatedly processing the entire application.

## 4.6 Transaction Engine

The transaction engine controls state-changing operations.

Responsibilities include:

- Transaction boundaries.
- Mutation validation.
- Constraint verification.
- Atomic commit.
- Failure handling.
- State consistency.
- Recovery.

## 4.7 Capability and Security Engine

The security engine controls what an application or operation is allowed to do.

The intended model includes:

- Explicit capabilities.
- Application isolation.
- Controlled memory access.
- Resource limits.
- Permission validation.
- Restricted execution.
- Impact verification.

## 4.8 Presentation and Visual Runtime

UAR aims to separate application semantics from the underlying rendering implementation.

DVR (Direct Visual Runtime) is the native rendering subsystem intended to provide:

- Native GPU rendering.
- Persistent visual state.
- Layout computation.
- Input handling.
- Incremental visual updates.
- Text and image rendering.

The long-term objective is to make native rendering a first-class part of the UAR application experience.

# 5. DVR — Direct Visual Runtime

DVR is the native visual rendering architecture associated with UAR.

Traditional applications frequently depend on HTML, CSS, DOM, and browser rendering engines.

DVR explores an alternative based on native Rust execution and GPU rendering.

Planned technology:

- Rust
- wgpu
- winit
- WGSL
- fontdue
- Native GPU resources

The long-term architecture includes:

- Visual state representation.
- Native rendering primitives.
- Layout engine.
- Interaction engine.
- GPU resource management.
- Text rendering.
- Image rendering.
- Incremental rendering.

DVR is intended to become a first-class presentation runtime rather than a separate conventional frontend framework.

# 6. Application Execution Model

The intended application lifecycle is:

```text
Application Definition
          |
          v
       Compile
          |
          v
      UAR Image
          |
          v
      Load Image
          |
          v
 Initialize Application
          |
          v
   Runtime Execution
          |
          v
   State and Operations
          |
          v
 Dependency Recalculation
          |
          v
 Constraint Verification
          |
          v
   Presentation Updates
```

The runtime should maintain the application as a coherent execution environment.

# 7. Deployment Vision

UAR is not intended to require a conventional frontend/backend deployment for every application.

The long-term deployment model is based on deploying UAR runtime instances and application images.

Conceptually:

```text
                  User Devices
                       |
                       |
              UAR Communication
                  Protocol
                       |
                       |
                UAR Runtime
                       |
          +------------+------------+
          |            |            |
       Shop App     CRM App     Finance App
          |            |            |
          +------------+------------+
                       |
                Unified Runtime
                 State Engine
                       |
                Persistent Storage
```

The runtime should be able to host multiple applications while maintaining their identity, state, permissions, and execution boundaries.

A dedicated UAR communication protocol is intended to support client interaction, application initialization, input events, state synchronization, and presentation updates.

The objective is not to expose every application operation as a conventional REST endpoint.

# 8. Technology Stack

| Component | Technology |
|---|---|
| Core runtime | Rust |
| Application definition | UAR declarative language |
| Application representation | UAR Image |
| Execution | Interpreter / Bytecode VM |
| Serialization | Serde |
| State management | UAR Memory Engine |
| Transactions | UAR Transaction Engine |
| Dependency tracking | UAR Dependency Engine |
| Native windowing | winit |
| GPU rendering | wgpu |
| GPU shaders | WGSL |
| Font rasterization | fontdue |

The technology stack may evolve as the architecture develops.

# 9. Development Roadmap

## Phase 1 — Unified Application Model

- Declarative application definitions.
- Semantic validation.
- Application identity.
- Properties and relationships.
- Derived properties.
- Constraints.
- Application images.

## Phase 2 — Execution Runtime

- Instruction execution.
- Memory management.
- Operation execution.
- Capability checks.
- Execution limits.
- Runtime lifecycle.

## Phase 3 — State and Transaction Infrastructure

- Persistent application state.
- Transaction isolation.
- Atomic mutations.
- Journaling.
- Snapshots.
- Recovery.
- Data integrity.

## Phase 4 — Reactive Computation

- Dependency graph.
- Incremental recomputation.
- Derived value propagation.
- Binding invalidation.
- Efficient update scheduling.

## Phase 5 — DVR Native Rendering

- Native window.
- GPU rendering.
- Scene representation.
- Layout.
- Text and image rendering.
- Input handling.
- Incremental rendering.

## Phase 6 — Unified Client and Communication

- UAR communication protocol.
- Client runtime.
- Application initialization.
- Input synchronization.
- Presentation synchronization.
- Reconnection and session recovery.

## Phase 7 — Production Deployment

- Application image deployment.
- Runtime lifecycle management.
- Application isolation.
- Persistent storage.
- Authentication.
- Backup and recovery.
- Monitoring.
- High availability.

## Phase 8 — Advanced Computing Capabilities

- Distributed application execution.
- Multi-device interaction.
- AI-native application interaction.
- Advanced scheduling.
- GPU-accelerated computation.
- Application-level resource optimization.

# 10. Engineering Philosophy

UAR follows several engineering principles:

1. Prefer architectural simplification over adding more abstraction layers.
2. Avoid unnecessary dependencies.
3. Keep the runtime deterministic wherever possible.
4. Prefer explicit execution semantics.
5. Avoid unnecessary code generation.
6. Preserve application state across runtime failures.
7. Make security part of execution rather than an afterthought.
8. Optimize through measurement, not assumptions.
9. Keep components modular without recreating conventional frontend/backend separation.
10. Build and validate functionality in small, independently compilable stages.

# 11. What UAR Is Not

UAR is not intended to be:

- Another frontend framework.
- Another backend framework.
- A conventional monolithic application.
- A database replacement with a new syntax.
- A REST API framework.
- An AI code-generation platform.
- A browser engine.
- A conventional microservices architecture.

Its ambition is to establish a different way of representing and executing applications.

# 12. Long-Term Objective

The long-term objective is to make UAR a complete application computing environment.

A developer should be able to define an application, compile it into a UAR image, execute it within the UAR runtime, maintain its state, enforce its business rules, and deliver its interface through a unified execution architecture.

Users should be able to interact with applications without needing to understand or manage the traditional collection of frontend, backend, API, and database components.

UAR aims to move software development from assembling disconnected application layers toward defining and executing unified applications.

---

**Project:** UAR — Unified Application Runtime

**Language:** Rust

**Status:** Active research and development

**Primary objective:** A unified computing architecture for application definition, execution, state, and presentation.
