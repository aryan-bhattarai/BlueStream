# Project: Cross-Platform Bluetooth Text Streaming & Agent Communication Service

## 1. Project Overview

I want to build a lightweight, cross-platform application that enables two computers (initially two laptops) to communicate with each other through a Bluetooth-based text streaming service.

The application should run continuously in the background on both computers, ideally as a system tray/menu bar application. Once installed and started, it should allow users and AI agents to exchange text messages seamlessly, almost like an extended clipboard that works across two devices.

The primary objective is to create a low-friction communication channel between two computers that supports both human interaction and programmatic interaction through AI agents.

### Core Architectural Philosophy: Functional Programming

**The entire project should follow a functional programming approach.**

I want the application designed and implemented using functional programming principles wherever practical. Do not default to object-oriented programming, classes, mutable state, or inheritance-based architectures.

Prioritize the following principles:

1. **Pure functions:** Business logic should consist primarily of pure functions that produce predictable outputs for given inputs.
2. **Immutability:** Prefer immutable data structures and avoid modifying shared state directly.
3. **Function composition:** Build complex operations by composing small, reusable functions.
4. **Higher-order functions:** Use functions that accept and return other functions where they improve abstraction and reusability.
5. **Explicit state management:** Represent application state explicitly and manage changes through predictable state transitions.
6. **Referential transparency:** Functions should be replaceable by their resulting values without changing program behavior.
7. **Declarative programming:** Describe what the application should accomplish rather than relying on sequences of imperative mutations.
8. **Separation of concerns:** Keep business logic independent of operating-system APIs, Bluetooth implementations, GUI frameworks, and external services.
9. **Algebraic data types:** Use appropriate sum types and product types to represent messages, application states, errors, connection states, and events.
10. **Explicit error handling:** Prefer Result/Either-style error handling over uncontrolled exceptions and implicit error propagation.

### Functional Core, Imperative Shell

Use the Functional Core, Imperative Shell architectural pattern.

The functional core should contain:

- Message creation and validation.
- Message serialization and deserialization.
- Message routing decisions.
- Conversation management.
- Message lifecycle and state transitions.
- Request-response correlation.
- Agent interaction logic.
- Connection state transition logic.
- Retry and delivery policies.
- Clipboard event processing decisions.
- Application configuration and validation.

The imperative shell should contain the unavoidable side effects:

- Bluetooth communication.
- Operating-system clipboard integration.
- Global keyboard shortcuts.
- System tray and desktop notifications.
- Filesystem and persistent storage.
- Background services.
- Local HTTP and WebSocket servers.
- External MCP communication.

The imperative shell should call the functional core and execute the effects requested by its outputs.

Avoid mixing business logic with side effects.

Do not create abstractions simply to make everything look functional. Keep the architecture practical, readable, testable, and maintainable.

## 2. Core User Experience

The application should be installed and running on both computers.

### Computer A → Computer B

1. The application starts automatically or can be launched manually.
2. It runs in the background and exposes a system tray/menu bar icon.
3. The user selects some text in any application on Computer A.
4. The user triggers a configurable global keyboard shortcut, preferably similar to the traditional copy shortcut.
5. The application intercepts the action, captures the selected text, and transmits it to Computer B.
6. Computer B receives the text and makes it available to the receiving application, user, or AI agent.

### Computer B → Computer A

The receiving side should be flexible. The incoming text can be processed by:

- A human who reads the message and manually responds.
- An AI agent that receives the message, processes it, and generates a response.
- Another application or script that reads the incoming message and writes a response programmatically.

Once a response is generated, it should be sent back through the same communication channel.

The response should automatically become available on Computer A, where the user or an application can retrieve it.

Communication must be bidirectional. Either computer should be able to initiate a message or respond to an existing message.

## 3. Clipboard Integration

I want the application to provide a seamless clipboard-like experience.

Requirements:

- Capture selected text through a configurable global keyboard shortcut.
- Support sending text without requiring users to manually open the application.
- Allow incoming text to be copied to the local clipboard.
- Provide configurable behavior for incoming messages:
  - Automatically copy received text to the clipboard.
  - Display a desktop notification.
  - Store it in an internal message buffer.
  - Require user confirmation before copying or displaying it.
- Avoid unintentionally transmitting passwords, sensitive information, or unrelated clipboard contents.
- Preserve Unicode characters, multiline text, and formatting where reasonably possible.

The application should distinguish between outgoing messages and incoming responses to prevent accidental message loops.

Implement clipboard interaction through an isolated adapter. Clipboard operations should not be mixed with the functional business logic.

## 4. Bluetooth Communication Layer

Bluetooth should be the primary communication mechanism between the two computers.

Requirements:

- Discover and pair the two computers.
- Establish a persistent communication channel where supported.
- Support bidirectional text transmission.
- Handle connection interruptions and automatically attempt reconnection.
- Buffer messages when the other computer is temporarily disconnected.
- Deliver buffered messages when the connection is restored.
- Handle message ordering, duplicate prevention, and delivery acknowledgments.
- Support messages larger than a single Bluetooth packet through appropriate application-level framing.
- Expose connection status through the system tray/menu bar interface.

Before implementation, investigate the appropriate cross-platform Bluetooth communication APIs and protocols for Windows, Linux, and macOS.

Do not assume Bluetooth Classic, BLE, or a particular transport protocol will work identically across all three platforms.

Evaluate the options and document their trade-offs.

Keep the transport layer modular so alternative transports, such as local Wi-Fi or TCP, can potentially be added later without rewriting the application logic.

Use a functional transport interface where appropriate. The application core should not depend on the concrete Bluetooth implementation.

## 5. Agent Integration: Skills and Communication Interface

This is one of the most important requirements.

I want AI agents running on either computer to interact with this service directly, without having to simulate keyboard shortcuts or interact with the GUI.

Design a programmatic interface that allows agents and external applications to read incoming messages and send responses.

Create reusable agent skills that expose the service's capabilities.

### Skill 1: Read Incoming Messages

Allows an agent to:

- Retrieve unread incoming messages.
- Read message contents.
- Identify the sender.
- Retrieve timestamps and message metadata.
- Check whether a message is a new request or a response to an existing request.
- Mark messages as read or processed.

### Skill 2: Send Messages

Allows an agent to:

- Send text to the connected computer.
- Send a response to an existing conversation.
- Initiate a new conversation.
- Include metadata such as message ID, conversation ID, sender, recipient, and timestamp.
- Receive delivery confirmation or error information.

### Skill 3: Monitor Incoming Messages

Allows an agent to:

- Subscribe to incoming messages.
- Receive notifications when new messages arrive.
- Wait for a response without continuously polling.
- Handle connection interruptions and reconnections.

### Skill 4: Conversation Management

Allows agents to:

- Retrieve conversation history.
- Associate responses with their original requests.
- Distinguish between independent messages and ongoing conversations.
- Track message delivery and processing status.

## 6. Agent Integration Architecture

Design the agent interface to be independent of any particular AI framework or vendor.

Consider exposing the functionality through:

- A local HTTP API.
- A WebSocket interface for real-time communication.
- A CLI for scripts and terminal-based agents.
- An MCP server so compatible AI agents can discover and invoke the service's tools.

If appropriate, implement MCP as the primary agent integration interface while keeping the underlying API independent.

The goal is to make this service usable by agents built with LangGraph, LangChain, OpenAI Agents SDK, Claude-based agents, custom Python scripts, or any other system capable of calling the exposed interface.

Provide clear documentation and reusable agent skill definitions describing when and how an agent should read messages, process them, and send responses.

Agent tools should expose well-defined inputs, outputs, and errors. Keep the agent interface independent of the underlying messaging implementation.

## 7. Message Protocol and Buffer Management

Design a structured message protocol rather than transmitting arbitrary strings without context.

Each message should support fields such as:

- `message_id`
- `conversation_id`
- `sender_id`
- `recipient_id`
- `message_type`
- `content`
- `timestamp`
- `correlation_id`
- `status`
- `metadata`

Support different message types, including:

- `request`
- `response`
- `notification`
- `system`

The internal message buffer should support:

- Reading messages.
- Writing messages.
- Tracking unread and processed messages.
- Associating requests with responses.
- Preventing duplicate processing.
- Maintaining conversation history.
- Handling multiple incoming messages.

The buffer should act as a shared communication interface between the GUI, Bluetooth transport layer, and external agents.

Clearly define whether messages are stored persistently or only in memory, and provide configurable retention behavior.

### Functional state management requirements

Represent message lifecycle as explicit state transitions.

For example:

`Created → Queued → Sent → Delivered → Read → Processed`

Failures should have explicit states, such as `Failed` or `Retrying`.

Implement transitions as pure functions that take the current state and an event and return the next state.

Avoid directly mutating message objects or allowing unrelated application components to modify message state.

## 8. System Tray / Background Application

The application should have a minimal interface.

It should:

- Run in the background.
- Start automatically on system startup, with user permission.
- Display a system tray/menu bar icon.
- Show whether the other computer is connected.
- Allow users to configure keyboard shortcuts.
- Allow users to pair or disconnect devices.
- Display recent messages.
- Provide basic configuration for clipboard behavior and notifications.
- Allow users to quit the application completely.

The GUI should not be the primary interaction mechanism. Most functionality should work through shortcuts and the agent API.

Keep UI state separate from application domain state.

## 9. Cross-Platform Requirements

The application should support:

- Windows
- Linux
- macOS

Prioritize a shared codebase and modular architecture.

Investigate appropriate technologies for:

- Background processes.
- Global keyboard shortcuts.
- Clipboard access.
- System tray integration.
- Bluetooth communication.
- Local API and WebSocket server.
- MCP server integration.

Prefer lightweight, reliable technologies over unnecessarily complex frameworks.

The chosen programming language and libraries should support functional programming principles effectively.

## 10. Security and Reliability

Since the application may transmit arbitrary text, security is important.

Implement:

- Authenticated device pairing.
- Encrypted communication where supported by the transport.
- Local API authentication.
- Protection against unauthorized applications accessing the message buffer.
- Configurable message retention.
- Explicit user consent for clipboard interception.
- Protection against accidental transmission loops.
- Graceful handling of disconnections and application restarts.

Do not expose the local agent API to the network by default. Bind it to localhost unless explicitly configured otherwise.

Treat incoming messages as untrusted input, especially when they originate from another computer or an external AI agent.

## 11. Code Quality and Functional Programming Standards

These standards should be followed throughout the project.

### Prefer

- Small, composable functions.
- Pure domain and business logic.
- Immutable data structures.
- Explicit function inputs and outputs.
- Algebraic data types and discriminated unions.
- Pattern matching where supported.
- Higher-order functions when useful.
- Function composition.
- Declarative transformations.
- Explicit state transitions.
- Result/Either-style error handling.
- Dependency injection through function arguments or explicit environment/configuration values.
- Functional Core, Imperative Shell architecture.

### Avoid

- Unnecessary classes and inheritance.
- Global mutable state.
- Shared mutable objects.
- Hidden side effects inside business logic.
- Large functions with multiple responsibilities.
- Deeply nested conditional logic.
- Excessive abstractions.
- Overengineering.
- Framework-specific business logic.
- Object-oriented design patterns when a simpler functional solution exists.

### Testing

Prioritize testing pure functions independently.

Implement:

- Unit tests for pure business logic.
- Property-based tests for message serialization, state transitions, and protocol invariants where appropriate.
- Integration tests for Bluetooth and local APIs.
- End-to-end tests for communication between two computers.
- Tests for disconnections, retries, duplicate messages, and concurrent incoming messages.

The functional core should be testable without requiring actual Bluetooth hardware or a running GUI.

## 12. Development Approach

Do not immediately start implementing the entire application.

First, investigate the technical feasibility and produce:

1. A comparison of Bluetooth communication approaches across Windows, Linux, and macOS.
2. A recommended technology stack with justification.
3. A high-level system architecture.
4. A component-level architecture showing how the GUI, clipboard listener, message buffer, transport layer, and agent interface interact.
5. A proposed message protocol.
6. An API specification.
7. A proposed MCP tool specification and agent skill structure.
8. A functional programming architecture explaining the functional core and imperative shell.
9. A proposed project directory structure.
10. A phased implementation roadmap.

After presenting the architecture, proceed with implementation in small, independently testable milestones.

### Suggested implementation milestones

**Milestone 1: Communication Proof of Concept**
- Establish communication between two computers.
- Send and receive text bidirectionally.
- Validate Bluetooth feasibility.
- Test reconnection behavior.

**Milestone 2: Functional Messaging Core**
- Implement message types and protocol.
- Implement message validation and serialization.
- Implement message lifecycle state transitions.
- Implement request-response correlation.
- Write unit and property-based tests.

**Milestone 3: Local Messaging Interface**
- Implement the internal message buffer.
- Expose local HTTP and WebSocket interfaces.
- Implement a CLI for sending and reading messages.

**Milestone 4: Agent Integration**
- Implement the MCP server.
- Implement agent tools and reusable skill definitions.
- Test interaction with an AI agent on either computer.

**Milestone 5: Clipboard Integration**
- Implement global keyboard shortcuts.
- Capture selected text.
- Send captured text automatically.
- Copy incoming responses to the clipboard.

**Milestone 6: Desktop Application**
- Implement system tray/menu bar functionality.
- Implement background execution.
- Implement startup behavior and notifications.
- Add basic configuration.

**Milestone 7: Reliability and Security**
- Implement authentication and encryption.
- Improve retry and reconnection logic.
- Add message persistence and retention.
- Test concurrent communication and failure scenarios.

**Milestone 8: Cross-Platform Packaging**
- Package for Windows, Linux, and macOS.
- Validate platform-specific functionality.
- Provide installation and configuration documentation.

Do not skip milestones or implement multiple complicated components simultaneously without validating the preceding components.

## 13. Expected Final Outcome

The final product should behave like a private, cross-platform communication bridge between two computers.

A user should be able to select text on one computer, press a shortcut, and have that text immediately become available on the other computer.

An AI agent on the receiving computer should be able to read that message through its exposed tools or skills, process it, and send a response back programmatically.

The response should then become available on the original computer through the same communication channel.

The application should be lightweight, always available, bidirectional, extensible, and reliable.

Most importantly, the entire application should maintain a functional programming architecture, with pure business logic, immutable state, composable functions, and clearly isolated side effects.

**Final instruction:** Prioritize architectural clarity, functional programming principles, practical implementation, and long-term maintainability. Do not introduce unnecessary complexity or prematurely optimize. Explain architectural decisions and trade-offs before implementing them.