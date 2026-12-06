CREATE DATABASE bookstack CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
CREATE DATABASE oxshelf CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
CREATE USER 'oracle'@'%' IDENTIFIED BY 'fixture-oracle';
CREATE USER 'candidate'@'%' IDENTIFIED BY 'fixture-candidate';
GRANT ALL ON bookstack.* TO 'oracle'@'%';
GRANT ALL ON oxshelf.* TO 'candidate'@'%';
