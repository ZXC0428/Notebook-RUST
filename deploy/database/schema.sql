-- Notebook-RUST 資料表。由 notebook-rust.exe --init-database 在空的資料庫執行，請勿對已有資料的資料庫執行。
CREATE TABLE dbo.Users (
    ID uniqueidentifier NOT NULL DEFAULT NEWID() CONSTRAINT PK_Users PRIMARY KEY,
    UserID nvarchar(100) NOT NULL CONSTRAINT UQ_Users_UserID UNIQUE,
    Name nvarchar(100) NOT NULL,
    [Password] nvarchar(512) NULL,
    Position nvarchar(50) NOT NULL DEFAULT N'User',
    Location nvarchar(100) NULL,
    Last_login datetime2 NULL,
    Email nvarchar(254) NULL,
    EmailVerifiedAt datetimeoffset NULL,
    EmailPromptDismissedAt datetimeoffset NULL
);

CREATE TABLE dbo.AccountVerificationCodes (
    CodeID uniqueidentifier NOT NULL DEFAULT NEWID() CONSTRAINT PK_AccountVerificationCodes PRIMARY KEY,
    UserID uniqueidentifier NOT NULL CONSTRAINT FK_AccountVerificationCodes_Users REFERENCES dbo.Users(ID),
    Purpose varchar(30) NOT NULL CONSTRAINT CK_AccountVerificationCodes_Purpose CHECK (Purpose IN ('verify_email','reset_password')),
    Email nvarchar(254) NULL,
    CodeHash nvarchar(512) NOT NULL,
    Attempts int NOT NULL DEFAULT 0,
    CreatedAt datetimeoffset NOT NULL DEFAULT SYSDATETIMEOFFSET(),
    ExpiresAt datetimeoffset NOT NULL,
    UsedAt datetimeoffset NULL
);
CREATE INDEX IX_AccountVerificationCodes_User_Purpose ON dbo.AccountVerificationCodes(UserID, Purpose, CreatedAt DESC);

CREATE TABLE dbo.Audit_logs (
    LogID int IDENTITY(1,1) NOT NULL CONSTRAINT PK_Audit_logs PRIMARY KEY,
    [Action] varchar(200) NOT NULL,
    CreatedAt datetimeoffset NOT NULL DEFAULT SYSDATETIMEOFFSET(),
    User_id varchar(100) NULL,
    Detail_json varchar(max) NULL,
    Remote_addr varchar(100) NULL
);
CREATE INDEX IX_Audit_logs_CreatedAt ON dbo.Audit_logs(CreatedAt DESC);
CREATE INDEX IX_Audit_logs_User_id_CreatedAt ON dbo.Audit_logs(User_id, CreatedAt DESC);

CREATE TABLE dbo.Documents (
    DocID nvarchar(64) NOT NULL CONSTRAINT PK_Documents PRIMARY KEY,
    User_ID uniqueidentifier NOT NULL CONSTRAINT FK_Documents_Users REFERENCES dbo.Users(ID),
    OriginalName nvarchar(512) NOT NULL,
    StorageName nvarchar(512) NOT NULL,
    UploadTime datetime2 NOT NULL DEFAULT SYSDATETIME(),
    Pages int NOT NULL
);
CREATE INDEX IX_Documents_User_ID ON dbo.Documents(User_ID);

CREATE TABLE dbo.DocVersion (
    ID nvarchar(64) NOT NULL CONSTRAINT PK_DocVersion PRIMARY KEY,
    FileName nvarchar(512) NOT NULL,
    Author nvarchar(100) NULL,
    Uploader uniqueidentifier NOT NULL CONSTRAINT FK_DocVersion_Users REFERENCES dbo.Users(ID),
    Size bigint NOT NULL,
    Pages int NOT NULL,
    Version nvarchar(100) NULL,
    UploadTime datetime2 NOT NULL DEFAULT SYSDATETIME(),
    PrivateOwner uniqueidentifier NULL
);
CREATE INDEX IX_DocVersion_Uploader_UploadTime ON dbo.DocVersion(Uploader, UploadTime DESC);

CREATE TABLE dbo.MappingRecord (
    RecordID nvarchar(64) NOT NULL CONSTRAINT PK_MappingRecord PRIMARY KEY,
    OldDocID nvarchar(64) NOT NULL CONSTRAINT FK_MappingRecord_OldDoc REFERENCES dbo.DocVersion(ID),
    NewDocID nvarchar(64) NOT NULL CONSTRAINT FK_MappingRecord_NewDoc REFERENCES dbo.DocVersion(ID),
    Creator uniqueidentifier NOT NULL CONSTRAINT FK_MappingRecord_Users REFERENCES dbo.Users(ID),
    Status int NOT NULL DEFAULT 0,
    IsPublish bit NOT NULL DEFAULT 0,
    CreateTime datetime2 NOT NULL DEFAULT SYSDATETIME(),
    RustElapsedMs bigint NULL
);
CREATE INDEX IX_MappingRecord_Creator_CreateTime ON dbo.MappingRecord(Creator, CreateTime DESC);

CREATE TABLE dbo.NoteTransferHistory (
    TransferID nvarchar(64) NOT NULL CONSTRAINT PK_NoteTransferHistory PRIMARY KEY,
    UserID uniqueidentifier NOT NULL CONSTRAINT FK_NoteTransferHistory_Users REFERENCES dbo.Users(ID),
    MappingID nvarchar(64) NOT NULL CONSTRAINT FK_NoteTransferHistory_MappingRecord REFERENCES dbo.MappingRecord(RecordID),
    SourceFileName nvarchar(512) NOT NULL,
    ResultName nvarchar(512) NOT NULL,
    CreateTime datetime2 NOT NULL DEFAULT SYSDATETIME(),
    RustElapsedMs bigint NULL
);
CREATE INDEX IX_NoteTransferHistory_UserID ON dbo.NoteTransferHistory(UserID, CreateTime DESC);

CREATE TABLE dbo.BackgroundTasks (
    TaskID nvarchar(64) NOT NULL CONSTRAINT PK_BackgroundTasks PRIMARY KEY,
    TaskType varchar(30) NOT NULL CONSTRAINT CK_BackgroundTasks_Type CHECK (TaskType IN ('mapping','migration')),
    UserID uniqueidentifier NOT NULL CONSTRAINT FK_BackgroundTasks_Users REFERENCES dbo.Users(ID),
    Status varchar(20) NOT NULL DEFAULT 'QUEUED' CONSTRAINT CK_BackgroundTasks_Status CHECK (Status IN ('QUEUED','PROCESSING','SUCCESS','ERROR')),
    PayloadJson nvarchar(max) NOT NULL,
    ErrorMessage nvarchar(max) NULL,
    Attempts int NOT NULL DEFAULT 0,
    CreatedAt datetimeoffset NOT NULL DEFAULT SYSDATETIMEOFFSET(),
    StartedAt datetimeoffset NULL,
    FinishedAt datetimeoffset NULL
);
CREATE INDEX IX_BackgroundTasks_Status_CreatedAt ON dbo.BackgroundTasks(Status, CreatedAt, TaskID);
CREATE INDEX IX_BackgroundTasks_UserID_Status ON dbo.BackgroundTasks(UserID, Status, CreatedAt DESC);
