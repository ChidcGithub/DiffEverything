# demo terraform
locals {
  env    = "prod"
  region = "us-east-1"
  ports  = [80, 443, 8443]
}

resource "aws_instance" "web" {
  ami           = "ami-456"
  instance_type = var.instance_type
  tags = {
    Name = "new"
  }
}
